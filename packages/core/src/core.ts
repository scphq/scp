import { canonical, canonicalPid, type ProcessObservation, processPid, sameInstance, validProcessHint } from "./process-key"
import {
  type AgentCandidate,
  type AgentSearchResult,
  agentCandidates,
  agentNotFoundMessage,
  agentTargetSegment,
  searchAgents,
  validateAgentQuery,
} from "./agent-search"
import { RATE_DURATIONS, RATE_LIMITS, type RateLimits } from "./protocol"
import { RUNNER_NAME, runnerReply, type ViaRecord } from "./runner"
import { canonicalPolicy, GROUP_NAME, matches, type Policy, policyRefusal, type PolicySubject, type ScopeSubject, validSelector } from "./policy"
import {
  ACTIVITY_KINDS,
  CLI_NAME,
  type ActivityKind,
  type ActivityRow,
  type AdoptResult,
  type AuditRow,
  type Claim,
  type DataClass,
  type Decision,
  type EndpointKind,
  type EndpointView,
  type Envelope,
  LIMITS,
  MESSAGE_KINDS,
  type MessageKind,
  type MessageReceipts,
  type PendingStop,
  type PeekLevel,
  type PeekResult,
  type PeekSeen,
  type PeekState,
  type PeekTurn,
  type PeerView,
  type Presence,
  type Reach,
  RelayError,
  SCOPE_PRESETS,
  reviveRecord,
  SPAWN_PROVIDER,
  type ScopeActor,
  type ScopeCap,
  type ScopeChange,
  type ScopeDirection,
  type ScopeEntry,
  type ScopePreset,
  type ScopeView,
  type SendParams,
  type SendResult,
  STATUS_STATES,
  type StatusState,
  type StopNudge,
  type StopWaitResult,
  type ThreadMessage,
  type Published,
  type TopicAccess,
  type TopicBoardRow,
  type TopicPublish,
  type TopicView,
  BROKER_WAKES,
  GENERIC_HARNESSES,
  harnessFits,
  keptHarness,
  validHandle,
  validHarness,
  type Wake,
  type WakeDecline,
  wakeDeclineOf,
  WAKES,
  type WhyResult,
  DEFAULT_USER,
  isLocalUser,
  legacyAddresses,
  LOCAL_USERS,
  stripLocal,
} from "./protocol"
import { digestText, PEEK, type PeekDigest, peekLevel, readText } from "./peek"
import { clock, shortId, stripControl, wrapMessage } from "./render"
import {
  admits,
  clipped,
  crossFleet,
  expandRules,
  hasScope,
  groupCapKey,
  isRoot,
  narrower,
  presetOf,
  PRESET_LISTS,
  relation,
  type ScopeCaps,
  relationText,
  scopeDecision,
  type ScopeDecision,
  type ScopeGroupRules,
  type ScopeNode,
  type ScopePolicyCap,
  type ScopeRules,
  type ScopeWorld,
} from "./scopes"
import type { JudgeAuditDetail, JudgeAuditEvent } from "./judge"
import { handbackOutput } from "./handback"
import { findSecret, redactSecrets } from "./scrub"
import { one, type Sql, type SqlValue } from "./sql"
import { utf8Bytes } from "./utf8"
import { isTopicAddress, narrowsAccess, localTopic, parseTopic, topicAccess, topicPublish } from "./topics"
import type { ObjCaller, ObjEvent, ObjLimits, ObjPrincipalView } from "./obj-types"
import { objParts } from "./obj-provider"
import { migrateObjectives, type ObjEndpointState, type ObjHost, Objectives, wellFormed } from "./objectives"

const GENERIC_SQL = `harness IN (${[...GENERIC_HARNESSES].map((h) => `'${h}'`).join(", ")})`

const RESET_REPORTS = "tool_reported = 0, hook_reported = 0, report_key = NULL, report_session = NULL, report_epoch = report_epoch + 1"

interface HookReport {
  transient?: boolean
  process?: string
  harnessSession?: string
  reportEpoch?: number | null
  onTakeover?: (epoch: number) => void
}

export const HUMAN_HANDLE = "_human"
/** an agent title's length cap */
export const TITLE_CHARS = 64
export const SYSTEM_HANDLE = "_relay"
export const GONE_PREFIX = "_gone_"

/** audit events a retrying client repeats: kept NOISE_KEEP_S, not LIMITS.auditKeepS, and one identical row per REFUSAL_DEDUPE_S */
const NOISE_EVENTS = ["scope_refused"]
const NOISE_KEEP_S = 86_400
const REFUSAL_DEDUPE_S = 60
/** the noise rows one sweep deletes at most, so a backlog drains over several sweeps instead of stalling one */
const NOISE_PRUNE_ROWS = 5000
const SQL_NOW_MS = `CAST(strftime('%s', 'now') AS INTEGER) * 1000`
/** how long a retried publish waits for its first try to reach other accounts' subscribers; past it, those it never confirmed count as refused */
const PUBLISH_SETTLE_MS = 600_000
const NOISE_SQL = NOISE_EVENTS.map((event) => `'${event}'`).join(", ")

const AUDIT_NO_DELETE = `CREATE TRIGGER IF NOT EXISTS audit_no_delete BEFORE DELETE ON audit
    WHEN OLD.at > ${SQL_NOW_MS} - ${LIMITS.auditKeepS * 1000} AND NOT (OLD.event IN (${NOISE_SQL}) AND OLD.at <= ${SQL_NOW_MS} - ${NOISE_KEEP_S * 1000})
    BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END`

const MIGRATION = [
  `CREATE TABLE IF NOT EXISTS endpoints (
    id TEXT PRIMARY KEY,
    handle TEXT NOT NULL UNIQUE,
    kind TEXT NOT NULL,
    harness TEXT,
    model TEXT,
    cwd TEXT,
    parent TEXT,
    labels TEXT NOT NULL DEFAULT '{}',
    status_state TEXT,
    status_note TEXT,
    token_hash TEXT,
    connections INTEGER NOT NULL DEFAULT 0,
    last_seen INTEGER,
    last_received_at INTEGER,
    last_received_hop INTEGER,
    created_at INTEGER NOT NULL,
    session TEXT,
    hook_seen INTEGER,
    hook_ended INTEGER,
    process TEXT,
    stop_blocks INTEGER
  )`,
  `CREATE UNIQUE INDEX IF NOT EXISTS endpoints_token ON endpoints (token_hash)`,
  `CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    thread TEXT NOT NULL,
    reply_to TEXT,
    kind TEXT NOT NULL,
    from_ep TEXT NOT NULL,
    to_addr TEXT NOT NULL,
    body TEXT NOT NULL,
    mime TEXT NOT NULL,
    data_class TEXT NOT NULL,
    attachments TEXT NOT NULL,
    hop INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    sender_tty INTEGER,
    require_reply INTEGER
  )`,
  `CREATE INDEX IF NOT EXISTS messages_thread ON messages (thread)`,
  `CREATE INDEX IF NOT EXISTS messages_reply_to ON messages (reply_to)`,
  `CREATE INDEX IF NOT EXISTS messages_created ON messages (created_at)`,
  `CREATE TABLE IF NOT EXISTS deliveries (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    message_id TEXT NOT NULL,
    endpoint TEXT NOT NULL,
    acked_at INTEGER,
    expires_at INTEGER NOT NULL,
    offered_until INTEGER,
    offered_hold TEXT,
    injected_at INTEGER,
    nudged_at INTEGER,
    deferred_at INTEGER,
    deferred_ack INTEGER
  )`,
  `CREATE INDEX IF NOT EXISTS deliveries_inbox ON deliveries (endpoint, acked_at, seq)`,
  `CREATE INDEX IF NOT EXISTS deliveries_message ON deliveries (message_id)`,
  `CREATE INDEX IF NOT EXISTS deliveries_expires ON deliveries (expires_at)`,
  `CREATE TABLE IF NOT EXISTS idempotency (
    from_ep TEXT NOT NULL,
    client_id TEXT NOT NULL,
    payload_hash TEXT NOT NULL,
    result TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (from_ep, client_id)
  )`,
  `CREATE TABLE IF NOT EXISTS pair_events (from_ep TEXT NOT NULL, to_ep TEXT NOT NULL, at INTEGER NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS pair_events_pair ON pair_events (from_ep, to_ep, at)`,
  `CREATE TABLE IF NOT EXISTS blocks (pair TEXT PRIMARY KEY, until INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS audit (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    event TEXT NOT NULL,
    endpoint TEXT,
    ref TEXT,
    detail TEXT NOT NULL DEFAULT '{}'
  )`,
  `CREATE INDEX IF NOT EXISTS audit_at ON audit (at)`,
  `CREATE TABLE IF NOT EXISTS grants (
    token_hash TEXT PRIMARY KEY,
    issuer TEXT NOT NULL,
    under TEXT NOT NULL,
    name TEXT,
    labels TEXT,
    caps TEXT,
    groups TEXT,
    used_by TEXT,
    created_at INTEGER NOT NULL,
    expires_at INTEGER NOT NULL,
    revoked_at INTEGER,
    spent_cwd TEXT,
    title TEXT,
    bound_process TEXT
  )`,
  `CREATE TABLE IF NOT EXISTS groups (name TEXT PRIMARY KEY, owner TEXT NOT NULL, tree TEXT, rules TEXT, pinned INTEGER NOT NULL DEFAULT 0, created_at INTEGER NOT NULL, id TEXT)`,
  `CREATE TABLE IF NOT EXISTS group_members (name TEXT NOT NULL, endpoint TEXT NOT NULL, added_by TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (name, endpoint))`,
  `CREATE TABLE IF NOT EXISTS policy_binds (policy TEXT NOT NULL, name TEXT NOT NULL, grp TEXT NOT NULL, PRIMARY KEY (policy, name))`,
  `CREATE TABLE IF NOT EXISTS policy_loads (policy TEXT PRIMARY KEY, at INTEGER NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS group_members_endpoint ON group_members (endpoint)`,
  `CREATE TABLE IF NOT EXISTS admins (subject TEXT NOT NULL, scope_kind TEXT NOT NULL, scope TEXT NOT NULL, scope_id TEXT, granted_at INTEGER NOT NULL, revoked_at INTEGER)`,
  `CREATE TABLE IF NOT EXISTS tree_events (tree TEXT NOT NULL, at INTEGER NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS tree_events_tree ON tree_events (tree, at)`,
  `CREATE TABLE IF NOT EXISTS spawn_via (
    spawner TEXT NOT NULL, name TEXT NOT NULL, runner TEXT NOT NULL, address TEXT, machine TEXT, ref TEXT, attach TEXT,
    created_at INTEGER NOT NULL, ended_at INTEGER, PRIMARY KEY (spawner, name)
  )`,
  `CREATE INDEX IF NOT EXISTS spawn_via_address ON spawn_via(address)`,
  `CREATE TABLE IF NOT EXISTS relay_migrations (name TEXT PRIMARY KEY, at INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS aliases (handle TEXT PRIMARY KEY, endpoint TEXT NOT NULL, created_at INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS activity (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    at INTEGER NOT NULL,
    endpoint TEXT NOT NULL,
    kind TEXT NOT NULL,
    tool TEXT,
    summary TEXT,
    agent TEXT
  )`,
  `CREATE TABLE IF NOT EXISTS peek_turns (id INTEGER PRIMARY KEY AUTOINCREMENT, endpoint TEXT NOT NULL, at INTEGER NOT NULL, role TEXT NOT NULL, text TEXT NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS peek_turns_endpoint ON peek_turns (endpoint, id)`,
  `CREATE TABLE IF NOT EXISTS topics (id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, owner TEXT NOT NULL, tree TEXT, access TEXT NOT NULL, grp TEXT, publish TEXT NOT NULL, retain INTEGER NOT NULL, seq INTEGER NOT NULL, created_at INTEGER NOT NULL, last_at INTEGER)`,
  `CREATE TABLE IF NOT EXISTS topic_members (topic TEXT NOT NULL, endpoint TEXT NOT NULL, publish INTEGER NOT NULL, added_by TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (topic, endpoint))`,
  `CREATE TABLE IF NOT EXISTS topic_subs (topic TEXT NOT NULL, endpoint TEXT NOT NULL, cursor INTEGER NOT NULL, muted INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (topic, endpoint))`,
  `CREATE INDEX IF NOT EXISTS topic_subs_endpoint ON topic_subs (endpoint)`,
  `CREATE TABLE IF NOT EXISTS topic_retained (topic TEXT NOT NULL, seq INTEGER NOT NULL, message_id TEXT NOT NULL, PRIMARY KEY (topic, seq))`,
  `CREATE INDEX IF NOT EXISTS topic_retained_message ON topic_retained (message_id)`,
  `CREATE TRIGGER IF NOT EXISTS audit_no_update BEFORE UPDATE ON audit BEGIN SELECT RAISE(ABORT, 'audit is append-only'); END`,
  AUDIT_NO_DELETE,
]

/** indexes for the per-request and periodic lookups, so none scans every endpoint or the whole audit */
const HOT_INDEXES = [
  `CREATE INDEX IF NOT EXISTS audit_event ON audit (event, endpoint, id)`,
  `CREATE INDEX IF NOT EXISTS audit_ref ON audit (event, ref)`,
  `CREATE INDEX IF NOT EXISTS endpoints_hooked ON endpoints (process) WHERE hook_seen IS NOT NULL AND process IS NOT NULL`,
  `CREATE INDEX IF NOT EXISTS endpoints_wake ON endpoints (waker_left) WHERE wake IS NOT NULL`,
  `CREATE INDEX IF NOT EXISTS endpoints_status ON endpoints (status_state) WHERE status_state IS NOT NULL`,
  `CREATE INDEX IF NOT EXISTS endpoints_revive ON endpoints (wake_tried) WHERE hibernate IS NOT NULL AND revive IS NOT NULL AND wake_ticket IS NOT NULL`,
  `CREATE INDEX IF NOT EXISTS messages_expires ON messages (expires_at)`,
  `CREATE INDEX IF NOT EXISTS endpoints_harness_session ON endpoints (harness_session) WHERE harness_session IS NOT NULL`,
  `CREATE INDEX IF NOT EXISTS endpoints_other ON endpoints (kind) WHERE kind != 'agent'`,
]

/** how far an agent's activity runs ahead of its last_seen before the {@link RelayCore.activeBy} index holds it: an agent in contact never writes there */
const ACTIVE_LEAD_MS = 3_600_000

export interface EndpointRow {
  /** the objectives item a spawn grant mapped this agent to, `{item, short_id, address}` as JSON */
  objective?: string | null
  obj_spend?: string | null
  obj_provider?: string | null
  id: string
  handle: string
  kind: EndpointKind
  harness: string | null
  model: string | null
  cwd: string | null
  parent: string | null
  labels: string
  status_state: StatusState | null
  status_note: string | null
  token_hash: string | null
  connections: number
  last_seen: number | null
  last_received_at: number | null
  last_received_hop: number | null
  created_at: number
  session: string | null
  /** Last accepted key, retained when the live session expires. Never a claim or placement proof. */
  session_key: string | null
  process_key: string | null
  tool_reported: number
  hook_reported: number
  /** Process and session at receipt time, even if another broker later rebinds this row. */
  report_key: string | null
  /** Harness session for these receipts only. The resume identity can outlive a binding. */
  report_session: string | null
  report_epoch: number
  hook_seen: number | null
  /** Last hook signal that the turn is active. A transient session claim alone refreshes hook_seen. */
  hook_turn: number | null
  /** Last hook from the owning harness, independent of presence and turn boundaries. */
  hook_owned: number | null
  hook_ended: number | null
  process: string | null
  stop_blocks: number | null
  /** the pushes that continued a stop since the last prompt or session start */
  pushes: number | null
  /** how many prompts the session's hooks reported: a stop that waits ends once it moves */
  prompts: number | null
  /** a hook showed the session the full preamble */
  briefed: number | null
  /** a hook showed the session who spawned it */
  introduced: number | null
  /** the stops late parent directives held since the session started */
  directive_holds: number | null
  pending_stop: string | null
  /** the harness's own session id, from the hook of the process that holds the endpoint: what `codex exec resume` takes */
  harness_session: string | null
  /** the harness session this one continues, as a fork of it: a claim that resumes none takes that one's offline endpoint back */
  harness_origin: string | null
  /** the transcript file the hook named with that session, `<session>.jsonl`: what spawn reads a Claude Code worker's result from */
  harness_transcript: string | null
  /** the root endpoint's id; null for a root */
  tree: string | null
  parent_ep: string | null
  /** a parent on another machine of the account, `<machine>/<handle>`: the row stays a root of its own tree */
  parent_addr: string | null
  /** JSON {@link LinkPending}: the parent a claim asked for under that was refused, tried again until it links */
  link_under: string | null
  /** the harness session id the tool surface that last claimed the row reported, null when a claim without an instance did */
  surface: string | null
  depth: number | null
  /** JSON {@link ScopeRules} */
  rules: string | null
  /** JSON {@link ScopeCaps} */
  caps: string | null
  title: string | null
  /** the title a hook last inferred: the title is inferred while it equals this */
  title_auto: string | null
  /** the prompt count when a summary last set the inferred title; null when the first prompt set it */
  title_turn: number | null
  /** the prompt count when the status note last changed or a hook last reminded the agent to refresh it */
  tldr_turn: number | null
  /** when a new spawn last took the endpoint over: mail and messages from before it were the earlier holder's */
  reset_at: number | null
  /** when a new spawn last took the endpoint over: with its id, names the holder another machine sees */
  spawned_at: number | null
  /** who may peek: null is off */
  peek: PeekLevel | null
  /** when the session last set its handle itself (join or rename): a later claim with another handle does not rename it back */
  named: number | null
  /** when the session itself or the human linked it under a parent by hand: a later root claim of it takes it back where it sits */
  linked: number | null
  /** how the session that holds the endpoint wakes it: a {@link Wake} other than none, or null */
  wake: string | null
  /** the live connections that set the wake */
  wakers: number
  /** when the last hook connection that set the wake closed */
  waker_left: number | null
  /** the provider whose wake hook resumes the hibernated session; null when it is not hibernated */
  hibernate: string | null
  /** the provider's opaque reference to the suspended session, handed to its wake hook */
  wake_ref: string | null
  hibernated_at: number | null
  /** when a wake hook last ran for it */
  wake_tried: number | null
  /** the wake hook runs that failed in a row */
  wake_fails: number
  /** `wake_failed: <reason>` after a failed run */
  wake_note: string | null
  /** the seconds the provider said a wake takes */
  wake_eta: number | null
  /** the reason the provider declined a wake, a short token such as `policy` or `budget` */
  wake_declined: string | null
  /** the message, and its sender, the decline was for */
  declined_message: string | null
  declined_from: string | null
  /** a held spawn's durable ref: when its holding connection goes without a hibernate or spawn_end, the broker hibernates it by `spawn` with this ref */
  hold_ref: string | null
  /** when a message was last queued into its inbox */
  mail_at: number | null
  /** the hash of the wake ticket the last `spawn` or revive waker run got: a claim with it takes the hibernated row back as its resumed session */
  wake_ticket: string | null
  /** hashes of outstanding tickets from earlier runs of this revivable hibernation */
  wake_tickets: string | null
  /** a revivable hibernation's `via`, how its session was started (its revive record's, else the provider); null when the ref is no revive record */
  revive: string | null
}

/** a wake hook run that is due: the hibernated endpoint, its provider and ref, and the newest unread message's metadata (never a body) */
export interface WakeJob {
  endpoint: string
  address: string
  handle: string
  provider: string
  ref: string | null
  /** the harness session id the endpoint's hooks last reported, when hibernated: a waker checks a ref against it */
  session?: string
  message: { id: string; from: string | null; kind: MessageKind; thread: string; created_at: string }
  unread: number
  /**
   * for provider {@link SPAWN_PROVIDER}: a one-time ticket with which the run's claim takes the endpoint back as its resumed session; for a
   * broker wake ({@link BROKER_WAKES}): one that binds the run's connection to the endpoint until the run ends
   */
  ticket?: string
}

/** an auto-named agent `endpoint` put back on the named endpoint `to` of its harness session or of the one it forks; `retired` once applied */
export interface Relinked {
  endpoint: string
  from: string
  to: string
  by: "session" | "origin"
  /** the endpoint taken is still held by its origin's idle harness process, as a background hand-off leaves it: applied only with `live` */
  live?: true
  retired?: string
}

/** what the broker's own tasks read about a local agent: never a message body */
export interface LocalAgent {
  id: string
  address: string
  handle: string
  harness: string | null
  cwd: string | null
  /** the parent's address; null for a root */
  parent: string | null
  /** the endpoints linked under it, in-process subagents aside */
  children: number
  /** its in-process subagents of its current session that are not done, however long ago they were active */
  subagents: number
  harness_session: string | null
  /** the harness session it continues as a fork, or null */
  harness_origin: string | null
  /** the harness session its last tool surface's claim reported, or null */
  surface: string | null
  state: StatusState | null
  presence: Presence
  historic: boolean
  /** its last work: its claim, a hook, a read or a message to it, never a connection's keepalive */
  worked_at: string
  /** when a message was last queued for it, or null */
  mail_at: string | null
  connections: number
  /** the provider of its hibernation, or null */
  hibernate: string | null
  unread: boolean
  /** when its newest unread message was sent, or null */
  unread_at: string | null
  /** a spawn grant it spent has a handback */
  handed_back: boolean
}

const OBJ_FLUSH_ATTEMPTS = 20

/** A held delivery consumes its claim and records the result in the send transaction. */
export interface HoldRelease {
  resolve(): void
  remember(result: SendResult | Published): void
}

/** Trusted Objectives metadata for a chat turn or an ask to its original target. */
export interface ObjTag {
  via: string | null
  obj: unknown
  comment?: string
  to?: string
}

export interface ObjOutbox {
  deliveries: { id: string; from: string; endpoints: string[]; addresses: string[]; seqs: number[]; via: string | null }[]
  events: { space: string; seq: number; event: ObjEvent; item: string | null }[]
  /** side chats to start or stop on the source endpoint's machine, after their change committed */
  chats: ({ start: Parameters<ObjHost["startChat"]>[0] } | { end: Parameters<ObjHost["endChat"]>[0] } | { message: Parameters<ObjHost["chatMessage"]>[0] })[]
}

export interface MessageRow {
  id: string
  thread: string
  reply_to: string | null
  kind: MessageKind
  from_ep: string
  to_addr: string
  body: string
  mime: string
  data_class: DataClass
  attachments: string
  hop: number
  created_at: number
  expires_at: number
  sender_tty: number | null
  require_reply: number | null
  link_parent: string | null
  via?: string | null
  topic_seq?: number | null
  obj?: string | null
  decision?: string | null
  choice?: string | null
  answered_at?: number | null
}

/** the ids a viewer sees, as a set or decided per id */
export type Shown = { has(id: string): boolean }

/** a claim's link under a parent that was refused and is tried again: the address it asked for, and why it is refused */
export interface LinkPending {
  under: string
  code: string
  message: string
}

function linkPending(text: string | null): LinkPending | undefined {
  if (text === null) return undefined
  try {
    const value = JSON.parse(text) as Partial<LinkPending>
    return typeof value?.under === "string" && typeof value.code === "string" && typeof value.message === "string"
      ? { under: value.under, code: value.code, message: value.message }
      : undefined
  } catch {
    return undefined
  }
}

type AdminScope = { scope_kind: string; scope: string; scope_id: string | null }

interface PassMemo {
  admins?: Map<string, AdminScope[]>
  listed?: EndpointRow[]
  via?: Map<string, ViaRecord[]>
  members?: Map<string, string[]>
  rows: Map<string, EndpointRow | undefined>
  scopes: Map<string, ScopeSubject>
  subjects: Map<string, PolicySubject>
  nodes: Map<string, ScopeNode | null>
  scope: { ancestors: Map<string, string[]>; limited: Map<string, boolean> }
}

function newPassMemo(): PassMemo {
  return { rows: new Map(), scopes: new Map(), subjects: new Map(), nodes: new Map(), scope: { ancestors: new Map(), limited: new Map() } }
}

/** a statement that only reads: anything else may change what a read pass derived */
const READ = /^\s*SELECT\b/i

type AdoptSend = (from: string, params: SendParams, origin: { link: "session" | "self" }) => Promise<SendResult>

export type MailWait =
  | { kind: "inbox"; after: number }
  | { kind: "reply"; request: string }
  | { kind: "stop"; transient: boolean; process?: string }
  | { kind: "inject"; transient: boolean; process?: string; promptOnly: boolean }

export interface CoreOptions {
  mailWaits?: (endpoint: string) => Iterable<MailWait> | undefined
  /** conformance only (`SCP_TEST_HOST_WRITE_FAILS`): a change whose result holds this text fails in the host's own write, after the engine's work */
  hostWriteFails?: string | undefined
  /** the local user's address part; `me` until a login names one */
  user?: string
  now?: () => number
  /** a synchronous hash for resume tokens (sha256 hex) */
  hash: (value: string) => string
  /** runs `fn` atomically: a local SQLite transaction, a Durable Object's transactionSync */
  transaction?: <T>(fn: () => T) => T
  /** count every sender but the relay itself, humans included, against the daily cap, and trust no client's terminal claim for a hop reset (default: agents and non-terminal humans count) */
  capEverySender?: boolean
  /** whether a process is running; without it every process holding an endpoint counts as running */
  alive?: (pid: number) => boolean
  /** when a process started, as a full harness-instance key spells it (Appendix E.3), checked against `expected`; undefined when it cannot be read */
  startOf?: (pid: number, expected: string) => string | undefined
  processPlatform?: string
  /** Repair and legacy age checks need fresh confirmation. Pending liveness reads return null, unavailable observations return undefined. */
  observeProcess?: (pid: number, purpose: "match" | "confirm" | "liveness") => ProcessObservation | null | undefined
  /** this host's machine name: what `machine:` selectors match for its endpoints */
  machine?: string
  /** the short hostname, matched by `machine:` selectors when `machine` is not set */
  hostname?: string
  limits?: Partial<RateLimits>
  /** @deprecated use limits.userPerDay */
  userPerDay?: number
  /** overrides LIMITS.endpointRetireS; `Infinity` keeps every endpoint row */
  endpointRetireS?: number
  /** overrides LIMITS.endpointRetireMax; `Infinity` retires every eligible row in one sweep */
  endpointRetireMax?: number
  /** @internal broker only, include retired human and system proxies in both sweeps */
  retireProxies?: boolean
  /** overrides LIMITS.historicAfterS; `Infinity` makes no agent historic */
  historicAfterS?: number
}

interface ProviderBinding {
  target: string
  /** Null until the first successful capabilities read. */
  home: string | null
}

interface ProviderGrant extends ProviderBinding {
  op_id: string
  endpoint: string
  holder: string
  from: string | null
  expires: number
  spend: Omit<BridgeSpend, "from_holder">
  legacy?: Pick<BridgeSpend, "title" | "granter_item">
  mapping?: NonNullable<EndpointView["objective"]>
}

const HOST_SEND_JSON = "CASE WHEN json_valid(value) THEN value END"

interface ProviderSend {
  target: string
  home: string
  op_id?: string
  expires: number
  state: "planning" | "planned" | "stored" | "forget"
  result?: Record<string, unknown>
  job?: number
}

interface BridgeSpend {
  granter: string
  from_holder?: string
  objective: { item?: string; kind?: "issue" | "project"; brief?: string }
  title: string
  granter_item?: string
}

interface BridgeGrant {
  op_id: string
  worker: string
  holder: string
  target: string
  attempts: number
  expires_at: number
  spend: BridgeSpend | null
  answer: { endpoint: string; mapping: NonNullable<EndpointView["objective"]> } | null
}

interface GrantRow {
  token_hash: string
  issuer: string
  under: string
  name: string | null
  labels: string | null
  title: string | null
  caps: string | null
  groups: string | null
  used_by: string | null
  /** the cwd the spender's claims connect from: set by the spending claim, moved only by a connecting claim that names one */
  spent_cwd: string | null
  /** the spawner's process key: a claim from its tree that carries no grant of its own takes this one */
  bound_process: string | null
  /** the peek level the spawn starts with when it has none */
  peek: string | null
  /** the spawn's prompt, scrubbed as a digest turn: its first peek turn once it joins; kept only with `peek` */
  prompt: string | null
  /** minted by `swarm spawn`, which waits on the harness it runs: its spawner's stop may wait for it; a spawn-env grant never holds one */
  spawn: number | null
  /** a spawn whose spawner never waits on it (`swarm spawn --no-push`): its messages and handback stay ordinary unread ones */
  no_push: number | null
  /** a spawn grant's steer key: its issuer's messages to the endpoint that spent it carry it, and the spawn's prompt names it */
  steer: string | null
  /** the objective the claim that spends it maps: `{item?, kind?, brief?}` or `false` */
  objective?: string | null
  obj_bridge?: string | null
  obj_provider?: string | null
  /** the handback a spawn_exit sent for this grant: there is one at most */
  handback: string | null
  /** when a push last showed a message from the grant's spender */
  pushed_at: number | null
  /** the last spawn run a handback went out for: run 1 is the first; null before any */
  run: number | null
  /** when the worker's spawner or an ancestor ended it (spawn_end): its spawn no longer holds it */
  ended_at: number | null
  created_at: number
  expires_at: number
  revoked_at: number | null
}

interface GroupRow {
  name: string
  owner: string
  tree: string | null
  rules: string | null
  pinned: number
  created_at: number
  id: string
}

/** a group from the table or the policy file, with its rules as entries per direction */
export interface TopicRow {
  id: string
  name: string
  owner: string
  tree: string | null
  access: string
  grp: string | null
  publish: string
  retain: number
  seq: number
  created_at: number
  last_at: number | null
}

interface TopicSubRow {
  topic: string
  endpoint: string
  cursor: number
  muted: number
  at: number
}

interface Group {
  name: string
  owner: string
  tree: string | null
  rules: { in?: ScopeEntry[]; out?: ScopeEntry[] }
  pinned: boolean
  policy: boolean
  /** unique to the group's row, made at creation; `policy` for a policy group */
  id: string
}

/** a group as a grant names it: a dropped and recreated group of the same name is another group */
interface GrantGroup {
  name: string
  id: string
  /** the issuer could widen when it named the group: joining gives the membership allowance */
  allow?: true
}

interface Placement {
  parent: EndpointRow | null
  grant: GrantRow | null
  refused: string | null
  /** why a stale grant was ignored for the lineage placement */
  ignored?: string
}

type ShellPlace = { kind: "unknown" } | { kind: "none" } | { kind: "self" } | { kind: "inside"; address: string } | { kind: "under"; address: string }

export function placementRefusal(handle: string, place: ShellPlace): string {
  const reason = `${handle} is placed in another tree or under another parent than this shell`
  const shell = `${reason}, which runs under`
  switch (place.kind) {
    case "unknown":
      return reason
    case "none":
      return `${shell} no agent`
    case "self":
      return `${shell} ${handle} itself`
    case "inside":
      return `${shell} ${place.address} inside ${handle}'s tree: give this job its own name`
    case "under":
      return `${shell} ${place.address}`
  }
}

export interface SessionPresence {
  connections: number
  wakers: number
  countedWaker?: boolean
  processKeys?: string[]
  sessions: string[]
  draining?: boolean
}

interface SessionPair {
  tool: EndpointRow
  hook: EndpointRow
  key: string
}

interface InstanceEvidence {
  pid: number
  caller: string
  hint: string | null
  observed: ProcessObservation | undefined
  rows: EndpointRow[]
  holders: string[]
  skew: boolean
  eventSession?: string | null
}

interface SessionAttempt {
  evidence?: InstanceEvidence
  mode: "hook" | "claim" | "resume"
  process: string
  session: string | null
  harnessSession: string | null
  before: EndpointRow[]
  holders: string[]
  live: Map<string, SessionPresence>
  direct?: SessionPair
}

export interface SessionProbe {
  snapshot: () => Map<string, SessionPresence>
  literalOnly?: boolean
  attempt?: SessionAttempt
  admitted?: { id: string; process: string }
  aligned?: { id: string; from: string; to: string }
  releasedHook?: string
}

type BeforeMerge = (visibleTo: (viewer: string) => boolean) => void

export interface SessionMerge {
  retired: string
  retiredEpoch: number
  from: string
  survivor: string
  survivorWas?: string
  session: string
}

interface ClaimScope {
  resolved?: EndpointRow
  processKey?: string
  probe?: SessionProbe
  /** the handle the claim asked for */
  handle: string
  /** a hook's claim that takes only what its session owns: no new row, none by handle search */
  joinOnly?: true
  lineage: string[]
  self?: string[]
  /** the hash of the claim's grant, or of the grant bound to its lineage */
  grant: string | null
  rules: ScopeRules
  groups: string[]
  cwd: string | null
  exact?: boolean
  /** the handle is the client's default for its harness and cwd, not a name given */
  derived?: boolean
  /** the hash of the claim's wake ticket */
  ticket?: string
  /** the claimant's nearest harness process, the end of its shell's walk (`self`), when that walk begins its lineage */
  nearest?: string
  /** the endpoint only the claimant's own session's hooks hold: never its lineage parent */
  hooks?: EndpointRow
  /** a hook's claim for a subagent of the endpoint `root` */
  subagent?: { id: string; type?: string; stop?: true; root: string }
  /** the agent the claim asks to be linked under */
  under?: string
  /** the connecting tool surface's own id: a claim with it supersedes the older surfaces of its harness session (rule 1) */
  instance?: string
  /** the tool surfaces other connections hold an endpoint with */
  surfaces?: (endpoint: string) => Surface[]
  /** the endpoints other connections hold as tool surfaces of a harness instance and session */
  holders?: (process: string, harnessSession: string) => string[]
}

/** a connection that holds an endpoint as a tool surface of a harness session: its harness-instance key and harness session id */
export interface Surface {
  process: string | null
  harness_session: string | null
}

const GRANT_TOKEN = /^krt_[0-9a-f]{64}$/
const WAKE_TICKET = /^kwt_[0-9a-f]{64}$/
/** a harness's session id as its hooks name it: a UUID or a similar token */
const HARNESS_SESSION = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/
/** a wake provider's name, as hibernate takes it and a waker is configured under */
export const WAKE_PROVIDER = /^[a-z0-9][a-z0-9-]{0,31}$/
const TRANSCRIPT_CHARS = 4096

/** a hook's transcript path for harness session `session`: an absolute path without control characters whose file is `<session>.jsonl` */
function transcriptPath(path: unknown, session: string): string | null {
  if (typeof path !== "string" || path.length > TRANSCRIPT_CHARS || !path.startsWith("/") || /[\u0000-\u001f\u007f]/.test(path)) return null
  return path.endsWith(`/${session}.jsonl`) ? path : null
}

/** how much of a steer's text a handback quotes */
const STEER_CLIP = 120
const STDERR_LABEL = `stderr (last ${LIMITS.stderrBytes / 1024} KB):`
const MESSAGE_SUFFIX_MIN = 4
const MESSAGE_SUFFIX = new RegExp(`^[0-9a-z]{${MESSAGE_SUFFIX_MIN},}$`)
const json = <T>(text: string | null | undefined, fallback: T): T => (text ? (JSON.parse(text) as T) : fallback)

/** a spawn grant's steer key: six random lowercase base36 characters */
function steerKey(): string {
  const buffer = new Uint8Array(6)
  crypto.getRandomValues(buffer)
  return Array.from(buffer, (b) => (b % 36).toString(36)).join("")
}

export function randomHex(bytes: number): string {
  const buffer = new Uint8Array(bytes)
  crypto.getRandomValues(buffer)
  return Array.from(buffer, (b) => b.toString(16).padStart(2, "0")).join("")
}

export function grantSpendId(now: number): string {
  return `g_${now}_${randomHex(16)}`
}

export function newId(prefix: string, now = Date.now()): string {
  return `${prefix}_${now.toString(36).padStart(9, "0")}${randomHex(8)}`
}

const iso = (ms: number | null): string | null => (ms === null ? null : new Date(ms).toISOString())

export function cleanText(value: unknown, field: string, max: number = LIMITS.textField): string | null {
  if (value === undefined || value === null) return null
  if (typeof value !== "string") throw new RelayError("invalid_params", `${field} must be a string`)
  const text = stripControl(value).trim()
  if (text.length > max) throw new RelayError("too_large", `${field} is longer than ${max} characters`)
  return text
}

/** {@link cleanText} on one line: every whitespace run, newlines included, is one space */
export function oneLine(value: unknown, field: string, max: number): string | null {
  return cleanText(typeof value === "string" ? value.replace(/\s+/g, " ") : value, field, max)
}

const OPTION_ID = /^[a-z0-9][a-z0-9_-]{0,31}$/
const DECISION_TYPE = /^[a-z][a-z0-9_-]{0,31}$/

function decisionMembers(value: unknown, what: string, known: string[]): Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new RelayError("invalid_params", `${what} is an object`)
  for (const key of Object.keys(value)) if (!known.includes(key)) throw new RelayError("invalid_params", `${what} takes no ${key}`)
  return value as Record<string, unknown>
}

/** a send's `decision` as the broker stores it (SPEC 7.14): checked, its text cleaned, empty and false members dropped, null as absent */
export function decisionParam(value: unknown): Decision {
  const d = decisionMembers(value, "decision", ["type", "title", "context", "options", "refs"])
  const type = d.type ?? "choice"
  if (typeof type !== "string" || !DECISION_TYPE.test(type))
    throw new RelayError("invalid_params", "decision.type is a lowercase name of at most 32 characters")
  const title = oneLine(d.title, "decision.title", 200)
  if (!title) throw new RelayError("invalid_params", "decision.title is the question, one line")
  const context = cleanText(d.context, "decision.context", 4096)
  if (!Array.isArray(d.options) || d.options.length < 1 || d.options.length > 16)
    throw new RelayError("invalid_params", "decision.options holds 1 to 16 options")
  const ids = new Set<string>()
  const options = d.options.map((raw) => {
    const o = decisionMembers(raw, "a decision option", ["id", "label", "effect", "recommended"])
    if (typeof o.id !== "string" || !OPTION_ID.test(o.id) || ids.has(o.id))
      throw new RelayError("invalid_params", "an option's id is a lowercase name of at most 32 characters, unique in the decision")
    ids.add(o.id)
    const label = oneLine(o.label, `option ${o.id}'s label`, 200)
    if (!label) throw new RelayError("invalid_params", `option ${o.id} needs a label`)
    const effect = oneLine(o.effect, `option ${o.id}'s effect`, 280)
    if (o.recommended != null && typeof o.recommended !== "boolean") throw new RelayError("invalid_params", "recommended is true or false")
    return { id: o.id, label, ...(effect ? { effect } : {}), ...(o.recommended === true ? { recommended: true as const } : {}) }
  })
  if (options.filter((o) => o.recommended).length > 1) throw new RelayError("invalid_params", "at most one option is recommended")
  if (d.refs != null && (!Array.isArray(d.refs) || d.refs.length > 8)) throw new RelayError("invalid_params", "decision.refs holds at most 8 references")
  const refs = ((d.refs ?? []) as unknown[]).map((ref) => {
    const line = oneLine(ref, "a decision ref", 512)
    if (!line) throw new RelayError("invalid_params", "a decision ref is a non-empty line")
    return line
  })
  return { type, title, ...(context ? { context } : {}), options, ...(refs.length ? { refs } : {}) }
}

/** the body the broker writes for a decision (SPEC 7.14) */
export function decisionBody(d: Decision): string {
  const options = d.options.map((o) => `- [${o.id}] ${o.label}${o.recommended ? " (recommended)" : ""}${o.effect ? ` - ${o.effect}` : ""}`)
  return [
    d.title,
    ...(d.context ? [d.context] : []),
    ["Options:", ...options].join("\n"),
    ...(d.refs ? [`Refs: ${d.refs.join(", ")}`] : []),
    "Answer with one option's id, or in your own words.",
  ].join("\n\n")
}

/** a stored decision as idempotency keys and judge fingerprints compare it, in an order no JSON member order changes */
export function decisionKey(d: Decision): unknown[] {
  return [d.type, d.title, d.context ?? null, d.options.map((o) => [o.id, o.label, o.effect ?? null, o.recommended === true]), d.refs ?? []]
}

/** what {@link RelayCore.decided} checked at a send's entry: the only source the core stores or hashes a decision or a choice from */
export type Decided = { decision?: Decision; choice?: string }

/** the idempotency and fingerprint members of a decided send; none for any other, so its key stays as it was */
export function decidedKey(decided: Decided | undefined): unknown[] {
  return [...(decided?.decision ? [["decision", decisionKey(decided.decision)]] : []), ...(decided?.choice ? [["choice", decided.choice]] : [])]
}

/** a stored decision: JSON of an object with a string title and an options array; anything else counts as none */
function storedDecision(text: string | null | undefined): Decision | undefined {
  if (!text) return undefined
  try {
    const value = JSON.parse(text) as Partial<Decision> | null
    return value && typeof value === "object" && typeof value.title === "string" && Array.isArray(value.options) ? (value as Decision) : undefined
  } catch {
    return undefined
  }
}

export function cleanLabels(labels: unknown): Record<string, string> {
  if (labels === undefined || labels === null) return {}
  if (typeof labels !== "object" || Array.isArray(labels)) throw new RelayError("invalid_params", "labels must be an object of strings")
  const out: Record<string, string> = {}
  const entries = Object.entries(labels as Record<string, unknown>)
  if (entries.length > 16) throw new RelayError("too_large", "at most 16 labels")
  for (const [key, value] of entries) {
    if (!/^[a-z0-9][a-z0-9._-]{0,31}$/.test(key)) throw new RelayError("invalid_params", `label ${JSON.stringify(key)} is not a valid name`)
    out[key] = cleanText(value, `label ${key}`, 128) ?? ""
  }
  return out
}

export class RelayCore {
  readonly user: string
  protected readonly now: () => number
  protected readonly hash: (value: string) => string
  protected readonly tx: <T>(fn: () => T) => T
  private readonly hasTransaction: boolean
  private readonly capEverySender: boolean
  readonly rates: Readonly<RateLimits>
  private readonly alive: (pid: number) => boolean
  private readonly startOf: ((pid: number, expected: string) => string | undefined) | undefined
  private readonly processPlatform: string | undefined
  private readonly observeProcess: CoreOptions["observeProcess"]
  private readonly started: number
  /** Skip repeat literal checks only for spellings this broker already verified. */
  private readonly checkedStarts = new Map<string, string>()
  private readonly hostMachine: string | null
  private readonly namedMachine: string | null
  private readonly hostname: string | null
  private readonly retention: { afterS: number; max: number; proxies: boolean }
  /** the idle time after which an agent is historic */
  protected readonly historicAfterS: number
  private policy: Policy | null = null
  private policySelectors: string[] = []
  private judgeSelectors: string[] = []
  private policyHasTreeRelations = false
  private policyHasNamedFleet = false
  /** the identity each policy `group:<name>` naming no policy group bound to when the policy's text first loaded: that group's then, or `none` */
  private policyBinds = new Map<string, string>()
  private scopeDepth = 0
  /** while a scope world derives a node: what it already derived of ancestor lists and limits */
  private scopeMemo: { ancestors: Map<string, string[]>; limited: Map<string, boolean> } | null = null
  /** while a read pass runs ({@link pass}): the rows, subjects and scope nodes it already derived; a write starts them over */
  private passMemo: PassMemo | null = null
  /** subagent titles from their parents' hooks, by `<parent id> <subagent id>`, until the subagent's first claim */
  private readonly subagentTitles = new Map<string, string>()
  private readonly pendingMail = new Set<string[]>()
  private readonly mailWaits: CoreOptions["mailWaits"]
  private readonly deferred = new WeakMap<
    RelayError,
    { endpoint: string | null; detail: Record<string, unknown>; once?: boolean } | { placement: () => RelayError }
  >()
  private readonly noise = new Map<string, number>()

  protected readonly sql: Sql
  protected hasRemote = false

  constructor(sql: Sql, options: CoreOptions) {
    this.sql = {
      all: (query, ...params) => {
        if (this.passMemo && !READ.test(query)) this.passMemo = newPassMemo()
        return sql.all(query, ...params)
      },
    }
    this.user = options.user ?? DEFAULT_USER
    this.now = options.now ?? Date.now
    this.mailWaits = options.mailWaits
    this.started = this.now()
    this.hash = options.hash
    this.hasTransaction = options.transaction !== undefined
    const tx = options.transaction ?? ((fn) => fn())
    const failing = options.hostWriteFails
    this.tx = (fn) => {
      const marks = this.objOutMarks()
      const revision = this.objIdentityRevision
      try {
        if (!failing) return tx(fn)
        return tx(() => {
          const out = fn()
          if (JSON.stringify(out ?? null).includes(failing)) throw new RelayError("unavailable", "the host's write failed")
          return out
        })
      } catch (error) {
        if (this.passMemo) this.passMemo = newPassMemo()
        this.objIdentityRevision = revision
        this.objOutRollback(marks)
        throw error
      }
    }
    this.capEverySender = options.capEverySender === true
    const rates = { ...RATE_LIMITS, ...(options.userPerDay !== undefined ? { userPerDay: options.userPerDay } : {}), ...options.limits }
    for (const key of Object.keys(RATE_LIMITS) as (keyof RateLimits)[]) {
      if (rates[key] == null || rates[key] === 0) rates[key] = RATE_LIMITS[key]
    }
    for (const key of RATE_DURATIONS) if (!Number.isFinite(rates[key]) || rates[key] <= 0) throw new RangeError(`${key} must be a positive duration`)
    this.rates = rates
    this.alive = options.alive ?? (() => true)
    this.startOf = options.startOf
    this.observeProcess = options.observeProcess
    this.processPlatform = options.processPlatform
    this.hostMachine = options.machine ?? options.hostname ?? null
    this.namedMachine = options.machine ?? null
    this.hostname = options.hostname ?? null
    this.retention = {
      afterS: options.endpointRetireS ?? LIMITS.endpointRetireS,
      max: options.endpointRetireMax ?? LIMITS.endpointRetireMax,
      proxies: options.retireProxies === true,
    }
    this.historicAfterS = options.historicAfterS ?? LIMITS.historicAfterS
  }

  /** a `machine` label naming this host by its hostname, as clients default it, names it by its machine name when one is set */
  private machineLabel(labels: Record<string, string>): Record<string, string> {
    if (this.namedMachine !== null && labels.machine !== undefined && labels.machine === this.hostname) labels.machine = this.namedMachine
    return labels
  }

  /** this host's own agent rows labelled with another machine (its name before a rename, or its hostname) take its machine name */
  relabelMachine(): number {
    const machine = this.namedMachine
    if (machine === null) return 0
    return this.tx(() => {
      let changed = 0
      for (const row of this.sql.all<EndpointRow>(`SELECT * FROM endpoints WHERE kind = 'agent' AND labels LIKE '%"machine"%'`)) {
        const labels = json<Record<string, string>>(row.labels, {})
        if (labels.machine === undefined || labels.machine === machine || !this.localRow(row)) continue
        const reconcile = this.policy?.groups?.length && this.groupAuthorityChange(row.id)
        this.sql.all(`UPDATE endpoints SET labels = ? WHERE id = ?`, JSON.stringify({ ...labels, machine }), row.id)
        if (reconcile) reconcile()
        changed++
      }
      return changed
    })
  }

  /** creates or upgrades the schema in one transaction, so a cold start commits once */
  migrate(): void {
    this.tx(() => {
      this.migrateSchema()
      const { index, expr } = this.activeBy()
      this.sql.all(`CREATE INDEX IF NOT EXISTS ${index} ON endpoints (${expr}) WHERE ${this.activeAhead()}`)
    })
  }

  protected migrateSchema(): void {
    for (const statement of MIGRATION) this.sql.all(statement)
    const columns = this.sql.all<{ name: string }>(`PRAGMA table_info(idempotency)`).map((c) => c.name)
    if (!columns.includes("payload_hash")) this.sql.all(`ALTER TABLE idempotency ADD COLUMN payload_hash TEXT NOT NULL DEFAULT ''`)
    const messageColumns = this.sql.all<{ name: string }>(`PRAGMA table_info(messages)`).map((c) => c.name)
    if (!messageColumns.includes("sender_tty")) this.sql.all(`ALTER TABLE messages ADD COLUMN sender_tty INTEGER`)
    if (!messageColumns.includes("require_reply")) this.sql.all(`ALTER TABLE messages ADD COLUMN require_reply INTEGER`)
    if (!messageColumns.includes("link_parent")) this.sql.all(`ALTER TABLE messages ADD COLUMN link_parent TEXT`)
    if (!messageColumns.includes("via")) this.sql.all(`ALTER TABLE messages ADD COLUMN via TEXT`)
    if (!messageColumns.includes("topic_seq")) this.sql.all(`ALTER TABLE messages ADD COLUMN topic_seq INTEGER`)
    if (!messageColumns.includes("obj")) this.sql.all(`ALTER TABLE messages ADD COLUMN obj TEXT`)
    if (!messageColumns.includes("decision")) this.sql.all(`ALTER TABLE messages ADD COLUMN decision TEXT`)
    if (!messageColumns.includes("choice")) this.sql.all(`ALTER TABLE messages ADD COLUMN choice TEXT`)
    if (!messageColumns.includes("answered_at")) this.sql.all(`ALTER TABLE messages ADD COLUMN answered_at INTEGER`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS messages_open_decisions ON messages (id) WHERE decision IS NOT NULL AND answered_at IS NULL`)
    migrateObjectives(this.sql, this.sqliteReviewGuards())
    const endpointColumns = this.sql.all<{ name: string }>(`PRAGMA table_info(endpoints)`).map((c) => c.name)
    if (!endpointColumns.includes("session")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN session TEXT`)
    if (!endpointColumns.includes("hook_seen")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN hook_seen INTEGER`)
    if (!endpointColumns.includes("hook_ended")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN hook_ended INTEGER`)
    if (!endpointColumns.includes("process")) {
      this.sql.all(`ALTER TABLE endpoints ADD COLUMN process TEXT`)
      this.sql.all(`UPDATE endpoints SET process = session WHERE session GLOB 'pid:[0-9]*'`)
    }
    if (!endpointColumns.includes("stop_blocks")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN stop_blocks INTEGER`)
    for (const [column, type] of [
      ["tree", "TEXT"],
      ["parent_ep", "TEXT"],
      ["parent_addr", "TEXT"],
      ["link_under", "TEXT"],
      ["surface", "TEXT"],
      ["tool_reported", "INTEGER NOT NULL DEFAULT 0"],
      ["hook_reported", "INTEGER NOT NULL DEFAULT 0"],
      ["report_key", "TEXT"],
      ["report_session", "TEXT"],
      ["report_epoch", "INTEGER NOT NULL DEFAULT 0"],
      ["depth", "INTEGER"],
      ["rules", "TEXT"],
      ["caps", "TEXT"],
      ["title", "TEXT"],
      ["reset_at", "INTEGER"],
      ["spawned_at", "INTEGER"],
      ["peek", "TEXT"],
      ["pushes", "INTEGER"],
      ["prompts", "INTEGER"],
      ["briefed", "INTEGER"],
      ["introduced", "INTEGER"],
      ["directive_holds", "INTEGER"],
      ["pending_stop", "TEXT"],
      ["harness_session", "TEXT"],
      ["harness_origin", "TEXT"],
      ["harness_transcript", "TEXT"],
      ["title_auto", "TEXT"],
      ["title_turn", "INTEGER"],
      ["tldr_turn", "INTEGER"],
      ["named", "INTEGER"],
      ["linked", "INTEGER"],
      ["wake", "TEXT"],
      ["wakers", "INTEGER NOT NULL DEFAULT 0"],
      ["waker_left", "INTEGER"],
      ["hibernate", "TEXT"],
      ["wake_ref", "TEXT"],
      ["hibernated_at", "INTEGER"],
      ["wake_tried", "INTEGER"],
      ["wake_fails", "INTEGER NOT NULL DEFAULT 0"],
      ["wake_note", "TEXT"],
      ["wake_eta", "INTEGER"],
      ["wake_declined", "TEXT"],
      ["declined_message", "TEXT"],
      ["declined_from", "TEXT"],
      ["hold_ref", "TEXT"],
      ["wake_ticket", "TEXT"],
      ["wake_tickets", "TEXT"],
      ["mail_at", "INTEGER"],
      ["revive", "TEXT"],
      ["objective", "TEXT"],
      ["obj_spend", "TEXT"],
      ["obj_provider", "TEXT"],
      ["session_key", "TEXT"],
      ["process_key", "TEXT"],
      ["hook_turn", "INTEGER"],
      ["hook_owned", "INTEGER"],
    ] as const) {
      if (!endpointColumns.includes(column)) this.sql.all(`ALTER TABLE endpoints ADD COLUMN ${column} ${type}`)
    }
    this.hasRemote = endpointColumns.includes("remote")
    if (!endpointColumns.includes("session_key")) {
      const candidates = this.sql.all<EndpointRow>(
        `SELECT * FROM endpoints WHERE kind = 'agent' AND process IS NOT NULL
         AND (session IS NOT NULL OR token_hash IS NOT NULL OR (parent_ep IS NULL AND hook_ended IS NULL))`,
      )
      for (const row of candidates)
        if (localAgent(row) && PROCESS_KEY.test(row.process!) && !row.session?.startsWith("sub:"))
          this.sql.all(`UPDATE endpoints SET session_key = COALESCE(session, process) WHERE id = ?`, row.id)
    }
    this.sql.all(
      `DELETE FROM aliases WHERE EXISTS (SELECT 1 FROM endpoints WHERE endpoints.handle = aliases.handle)
       OR NOT EXISTS (SELECT 1 FROM endpoints WHERE id = aliases.endpoint AND kind = 'agent' ${this.hasRemote ? "AND remote IS NULL" : ""}
         AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' AND substr(handle, 1, 5) != 'gone:')`,
    )
    const adminColumns = this.sql.all<{ name: string }>(`PRAGMA table_info(admins)`).map((c) => c.name)
    if (!adminColumns.includes("scope_id")) this.sql.all(`ALTER TABLE admins ADD COLUMN scope_id TEXT`)
    const grantColumns = this.sql.all<{ name: string }>(`PRAGMA table_info(grants)`).map((c) => c.name)
    for (const column of ["spent_cwd", "title", "bound_process", "peek", "prompt"])
      if (!grantColumns.includes(column)) this.sql.all(`ALTER TABLE grants ADD COLUMN ${column} TEXT`)
    if (!grantColumns.includes("spawn")) this.sql.all(`ALTER TABLE grants ADD COLUMN spawn INTEGER`)
    if (!grantColumns.includes("no_push")) this.sql.all(`ALTER TABLE grants ADD COLUMN no_push INTEGER`)
    if (!grantColumns.includes("handback")) this.sql.all(`ALTER TABLE grants ADD COLUMN handback TEXT`)
    if (!grantColumns.includes("pushed_at")) this.sql.all(`ALTER TABLE grants ADD COLUMN pushed_at INTEGER`)
    if (!grantColumns.includes("steer")) this.sql.all(`ALTER TABLE grants ADD COLUMN steer TEXT`)
    if (!grantColumns.includes("objective")) this.sql.all(`ALTER TABLE grants ADD COLUMN objective TEXT`)
    if (!grantColumns.includes("obj_provider")) this.sql.all(`ALTER TABLE grants ADD COLUMN obj_provider TEXT`)
    if (!grantColumns.includes("obj_bridge")) this.sql.all(`ALTER TABLE grants ADD COLUMN obj_bridge TEXT`)
    this.sql.all(`CREATE TABLE IF NOT EXISTS obj_bridge_grants (
      id INTEGER PRIMARY KEY, op_id TEXT NOT NULL UNIQUE, worker TEXT NOT NULL, holder TEXT NOT NULL, target TEXT NOT NULL,
      spend TEXT, answer TEXT, attempts INTEGER NOT NULL DEFAULT 0, next_at INTEGER NOT NULL, expires_at INTEGER NOT NULL)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS obj_bridge_worker ON obj_bridge_grants (worker, id)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS obj_bridge_due ON obj_bridge_grants (next_at)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS obj_bridge_expiry ON obj_bridge_grants (expires_at) WHERE spend IS NOT NULL`)
    if (!grantColumns.includes("run")) this.sql.all(`ALTER TABLE grants ADD COLUMN run INTEGER`)
    if (!grantColumns.includes("ended_at")) this.sql.all(`ALTER TABLE grants ADD COLUMN ended_at INTEGER`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS grants_bound ON grants (bound_process)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS grants_issuer ON grants (issuer)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS grants_used ON grants (used_by)`)
    const groupColumns = this.sql.all<{ name: string }>(`PRAGMA table_info(groups)`).map((c) => c.name)
    if (!groupColumns.includes("id")) this.sql.all(`ALTER TABLE groups ADD COLUMN id TEXT`)
    for (const row of this.sql.all<{ name: string }>(`SELECT name FROM groups WHERE id IS NULL`))
      this.sql.all(`UPDATE groups SET id = ? WHERE name = ?`, newId("grp", this.now()), row.name)
    this.sql.all(`CREATE INDEX IF NOT EXISTS endpoints_process ON endpoints (process)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS endpoints_parent ON endpoints (parent_ep)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS endpoints_session ON endpoints (session)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS endpoints_session_key ON endpoints (session_key)`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS endpoints_seen ON endpoints (COALESCE(last_seen, created_at))`)
    const deliveryColumns = this.sql.all<{ name: string }>(`PRAGMA table_info(deliveries)`).map((c) => c.name)
    if (!deliveryColumns.includes("offered_until")) this.sql.all(`ALTER TABLE deliveries ADD COLUMN offered_until INTEGER`)
    if (!deliveryColumns.includes("offered_hold")) this.sql.all(`ALTER TABLE deliveries ADD COLUMN offered_hold TEXT`)
    if (!deliveryColumns.includes("injected_at")) this.sql.all(`ALTER TABLE deliveries ADD COLUMN injected_at INTEGER`)
    if (!deliveryColumns.includes("nudged_at")) this.sql.all(`ALTER TABLE deliveries ADD COLUMN nudged_at INTEGER`)
    if (!deliveryColumns.includes("restated_at")) this.sql.all(`ALTER TABLE deliveries ADD COLUMN restated_at INTEGER`)
    if (!deliveryColumns.includes("deferred_at")) this.sql.all(`ALTER TABLE deliveries ADD COLUMN deferred_at INTEGER`)
    if (!deliveryColumns.includes("deferred_ack")) this.sql.all(`ALTER TABLE deliveries ADD COLUMN deferred_ack INTEGER`)
    const activityColumns = this.sql.all<{ name: string }>(`PRAGMA table_info(activity)`).map((c) => c.name)
    if (!activityColumns.includes("agent")) this.sql.all(`ALTER TABLE activity ADD COLUMN agent TEXT`)
    if (!this.byHandle(SYSTEM_HANDLE)) {
      this.sql.all(
        `INSERT INTO endpoints (id, handle, kind, harness, labels, created_at) VALUES (?, ?, 'system', 'relay', '{}', ?)`,
        newId("ep", this.now()),
        SYSTEM_HANDLE,
        this.now(),
      )
    }
    if (!this.byHandle(HUMAN_HANDLE)) {
      this.sql.all(
        `INSERT INTO endpoints (id, handle, kind, harness, labels, created_at) VALUES (?, ?, 'human', 'human', '{}', ?)`,
        newId("ep", this.now()),
        HUMAN_HANDLE,
        this.now(),
      )
    }
    for (const index of HOT_INDEXES) this.sql.all(index)
    const trigger = one<{ sql: string }>(this.sql, `SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = 'audit_no_delete'`)
    const flat = (sql: string | undefined) => sql?.replace("IF NOT EXISTS ", "").replace(/\s+/g, " ")
    if (flat(trigger?.sql) !== flat(AUDIT_NO_DELETE)) {
      this.sql.all(`DROP TRIGGER IF EXISTS audit_no_delete`)
      this.sql.all(AUDIT_NO_DELETE)
    }
    this.migrateTreePreset()
  }

  /** every stored list that is exactly `tree:self`, the tree preset's old list, narrows once to the preset's list */
  private migrateTreePreset(): void {
    const name = "tree_preset_narrowed"
    if (one(this.sql, `SELECT name FROM relay_migrations WHERE name = ?`, name)) return
    const tree = PRESET_LISTS.tree
    const old = (sels: string[] | undefined) => sels?.length === 1 && sels[0] === "tree:self"
    const oldEntries = (sels: ScopeEntry[]) => sels.length === 1 && JSON.stringify(sels[0]) === `{"sel":"tree:self"}`
    const change = (list: string, dir: ScopeDirection) => ({ list, dir, before: ["tree:self"], after: tree })
    this.tx(() => {
      for (const row of this.sql.all<EndpointRow>(`SELECT * FROM endpoints WHERE rules IS NOT NULL OR caps IS NOT NULL ORDER BY rowid`)) {
        const lists: ReturnType<typeof change>[] = []
        const rules = json<ScopeRules>(row.rules, {})
        for (const dir of ["in", "out"] as const) {
          if (!old(rules[dir])) continue
          rules[dir] = [...tree]
          lists.push(change("own rules", dir))
        }
        const caps = this.capsOf(row)
        for (const cap of caps.caps) {
          if (!oldEntries(cap.sels)) continue
          cap.sels = tree.map((sel) => ({ sel }))
          lists.push(change(`cap ${cap.id}`, cap.dir))
        }
        if (!lists.length) continue
        this.sql.all(`UPDATE endpoints SET rules = ? WHERE id = ?`, Object.keys(rules).length ? JSON.stringify(rules) : null, row.id)
        this.saveCaps(row.id, caps)
        this.audit("scope_migrate", row.id, null, { target: this.address(row), lists })
      }
      for (const grant of this.sql.all<GrantRow>(`SELECT * FROM grants WHERE used_by IS NULL AND revoked_at IS NULL AND caps IS NOT NULL ORDER BY rowid`)) {
        const caps = json<{ dir: ScopeDirection; sels: ScopeEntry[] }[]>(grant.caps, [])
        const changed = caps.filter((cap) => oldEntries(cap.sels))
        if (!changed.length) continue
        for (const cap of changed) cap.sels = tree.map((sel) => ({ sel }))
        this.sql.all(`UPDATE grants SET caps = ? WHERE token_hash = ?`, JSON.stringify(caps), grant.token_hash)
        const under = this.byId(grant.under)
        this.audit("scope_migrate", grant.under, null, {
          target: under ? this.address(under) : grant.under,
          grant: true,
          lists: changed.map((cap) => change("grant", cap.dir)),
        })
      }
      this.sql.all(`INSERT INTO relay_migrations (name, at) VALUES (?, ?)`, name, this.now())
    })
  }

  /**
   * null opens everything; a policy restricts who may message whom. Its `group:` bindings are stored per policy, selector order aside, so the
   * same policy loaded again keeps them while it is among the last ${LIMITS.policyLoadsKept} loaded
   */
  setPolicy(policy: Policy | null): void {
    const previous = this.policy
    const binds = this.policyBinds
    try {
      this.tx(() => {
        const reconcile = (previous?.groups?.length || policy?.groups?.length) && this.groupAuthorityChange()
        this.loadPolicy(policy)
        if (this.passMemo) this.passMemo = newPassMemo()
        if (reconcile) reconcile()
      })
    } catch (error) {
      this.policy = previous
      this.policyBinds = binds
      this.setPolicySelectors(previous)
      throw error
    }
  }

  private setPolicySelectors(policy: Policy | null): void {
    const boundaries = policy?.judge?.boundaries ?? []
    this.judgeSelectors = boundaries.flatMap(({ from, to }) => [from, to])
    const sels = [
      ...(policy?.rules ?? []).flatMap((rule) => [rule.match, ...(rule.scope ?? []), ...(rule.send_to ?? []), ...(rule.accept_from ?? [])]),
      ...(policy?.groups ?? []).flatMap((group) => [...group.members, ...(group.rules ?? []), ...(group.in ?? []), ...(group.out ?? [])]),
    ]
    this.policySelectors = sels
    const hasSelector = (test: (sel: string) => boolean) => sels.some(test) || this.judgeSelectors.some(test)
    this.policyHasTreeRelations = boundaries.some((boundary) => boundary.across === "tree") || hasSelector(treeRelation)
    this.policyHasNamedFleet = hasSelector(namedFleet)
  }

  private loadPolicy(policy: Policy | null): void {
    this.policy = policy
    this.policyBinds = new Map()
    this.setPolicySelectors(policy)
    if (!policy) return
    const key = this.hash(canonicalPolicy(policy))
    const fixed = new Set((policy.groups ?? []).map((group) => group.name))
    this.sql.all(`DELETE FROM policy_loads WHERE policy = ?`, key)
    this.sql.all(`INSERT INTO policy_loads (policy, at) VALUES (?, ?)`, key, this.now())
    this.sql.all(`DELETE FROM policy_loads WHERE policy NOT IN (SELECT policy FROM policy_loads ORDER BY at DESC, rowid DESC LIMIT ${LIMITS.policyLoadsKept})`)
    this.sql.all(`DELETE FROM policy_binds WHERE policy NOT IN (SELECT policy FROM policy_loads)`)
    for (const row of this.sql.all<{ name: string; grp: string }>(`SELECT name, grp FROM policy_binds WHERE policy = ?`, key))
      this.policyBinds.set(row.name, row.grp)
    for (const sel of this.policySelectors) {
      const name = sel.startsWith("group:") ? sel.slice("group:".length) : undefined
      if (name === undefined || name === "self" || fixed.has(name) || this.policyBinds.has(name)) continue
      const group = GROUP_NAME.test(name) ? this.groupByName(name) : undefined
      this.policyBinds.set(name, group ? this.groupId(group) : "none")
      this.sql.all(`INSERT INTO policy_binds (policy, name, grp) VALUES (?, ?, ?)`, key, name, this.policyBinds.get(name)!)
    }
  }

  /** why the policy refuses a message between two addresses, or null */
  checkPolicy(from: string, to: string): string | null {
    return policyRefusal(this.policy, this.policySubject(from), this.policySubject(to), this.policyBound)
  }

  /** the subject the policy checks for an address */
  protected policySubject(address: string): PolicySubject {
    return this.subject(this.resolve(address))
  }

  // endpoints

  /**
   * The connection's claim of an agent endpoint; an offline endpoint of the same harness and handle is taken back with its inbox, when
   * {@link proven} lets it, and a claim with a session joins that session's endpoint while it is not offline. A connecting claim joins it only when no
   * connection holds it and the claim comes from the harness process that last claimed it (its process key), and with a full key
   * when an earlier connection held it; otherwise it gets the next free handle. The connecting claim's handle wins over another name the
   * session's hooks claimed first, so the order of the two does not matter: the handles are walked as a claim with no hooks walks them, and the
   * hooks' endpoint, with its mail and status, is renamed to the first free one (`<handle>-<n>` past one another agent holds), or left for an
   * offline endpoint of that handle the claim may take over, which it takes back with the hooks' unread mail. A transient claim (a hook) marks the endpoint
   * seen without connecting. It takes an offline endpoint by its handle from another harness process only once that session ended or
   * went quiet for ${LIMITS.restartGraceS} s, and then drops the old token, so the session's shim can join it.
   */
  claim(
    claim: Claim,
    options: {
      transient?: boolean
      probe?: SessionProbe
      self?: unknown
      instance?: string
      surfaces?: (endpoint: string) => Surface[]
      holders?: (process: string, harnessSession: string) => string[]
    } = {},
  ): {
    endpoint: EndpointView
    token?: string
    created?: true
    superseded?: true
    subagent?: true
    rehomed?: { from: string }
    handedOff?: { from: string; retired: string }
    linkRefused?: LinkPending
  } {
    const subagent = subagentOf(claim.subagent)
    const harness = cleanText(claim.harness, "harness", 32) ?? "cli"
    if (!validHarness(harness)) throw new RelayError("invalid_params", `harness ${JSON.stringify(harness)} is not a valid name`)
    const wanted = cleanText(claim.handle, "handle", 63) ?? harness
    if (!validHandle(wanted)) throw new RelayError("invalid_params", `handle ${JSON.stringify(wanted)} is not valid: lowercase letters, digits, . _ -`)
    const fields = {
      model: cleanText(claim.model, "model", 128),
      cwd: cleanText(claim.cwd, "cwd", 1024),
      parent: cleanText(claim.parent, "parent", 128),
      labels: JSON.stringify(this.machineLabel(cleanLabels(claim.labels))),
      session: cleanText(claim.session, "session", 128),
      process: cleanText(claim.process, "process", 128),
      harness_session: cleanText(claim.harness_session, "harness_session", 128),
      harness_origin: cleanText(claim.harness_origin, "harness_origin", 128),
    }
    if (fields.process !== null && !ANY_PROCESS_KEY.test(fields.process)) throw new RelayError("invalid_params", "process is a key pid:<pid>[:<start time>]")
    this.checkProcessHint(claim.process, claim.process_key)
    for (const name of ["harness_session", "harness_origin"] as const)
      if (fields[name] !== null && !HARNESS_SESSION.test(fields[name]))
        throw new RelayError("invalid_params", `${name} is a harness's session id: letters, digits, . _ : -`)
    const under = cleanText(claim.under, "under", 128) || null
    const leaked = [wanted, fields.model, fields.cwd, fields.parent, fields.labels, fields.session, fields.harness_session, fields.harness_origin, under]
      .map((v) => (v ? findSecret(v) : null))
      .find(Boolean)
    if (leaked) throw new RelayError("secret_refused", `the claim looks like it carries a credential (${leaked})`)
    if (claim.harness_handoff !== undefined && typeof claim.harness_handoff !== "boolean")
      throw new RelayError("invalid_params", "harness_handoff is true or false")
    if (claim.derived !== undefined && typeof claim.derived !== "boolean") throw new RelayError("invalid_params", "derived is true or false")
    if (claim.join_only !== undefined && typeof claim.join_only !== "boolean") throw new RelayError("invalid_params", "join_only is true or false")
    if (claim.grant !== undefined && (typeof claim.grant !== "string" || !GRANT_TOKEN.test(claim.grant)))
      throw new RelayError("invalid_params", "grant is a krt_ token")
    if (claim.ticket !== undefined && (typeof claim.ticket !== "string" || !WAKE_TICKET.test(claim.ticket)))
      throw new RelayError("invalid_params", "ticket is a kwt_ wake ticket")
    const scope: ClaimScope = {
      handle: wanted,
      ...(claim.process_key !== undefined ? { processKey: claim.process_key } : {}),
      lineage: lineageKeys(claim.lineage),
      grant: claim.grant === undefined ? null : this.hash(claim.grant),
      rules: this.claimRules(claim),
      groups: groupNames(claim.groups, "groups"),
      cwd: fields.cwd,
      exact: claim.exact === true && !subagent,
      ...(under !== null && !subagent ? { under } : {}),
      ...(claim.derived === true ? { derived: true } : {}),
      ...(claim.join_only === true && options.transient === true && !subagent ? { joinOnly: true } : {}),
      ...(claim.ticket !== undefined && !subagent ? { ticket: this.hash(claim.ticket) } : {}),
      ...(options.instance !== undefined && !subagent ? { instance: options.instance } : {}),
      ...(options.probe ? { probe: options.probe } : {}),
      ...(options.surfaces ? { surfaces: options.surfaces } : {}),
      ...(options.holders ? { holders: options.holders } : {}),
    }
    const self = lineageKeys(options.self)
    if (scope.exact) scope.self = self
    const nearest = self.at(-1)
    if (nearest !== undefined && PROCESS_KEY.test(nearest) && self.every((key, i) => scope.lineage[i] === key)) scope.nearest = nearest
    return this.scopeTx(() => {
      if (subagent) {
        const root = this.subagentRoot(scope, harness, fields.session, fields.process, options.transient === true)
        Object.assign(scope, { handle: subagentHandle(root.handle, subagent), grant: null, subagent: { ...subagent, root: root.id } })
        fields.session = `sub:${subagent.id}:${fields.session ?? root.id}`.slice(0, 128)
        const had = one<{ id: string }>(
          this.sql,
          `SELECT id FROM endpoints WHERE kind = 'agent' AND harness = ? AND (session = ? OR (handle = ? AND parent_ep = ?)) LIMIT 1`,
          harness,
          fields.session,
          scope.handle,
          root.id,
        )
        if (subagent.stop && !had) throw new RelayError("not_found", "that subagent has no endpoint: it never ran a tool")
        const claimed = this.claimRow(scope.handle, harness, fields, true, scope)
        const titled = this.takeSubagentTitle(root.id, subagent.id, claimed.endpoint.id)
        const resumed =
          !subagent.stop &&
          one(this.sql, `UPDATE endpoints SET status_state = 'working' WHERE id = ? AND status_state = 'done' RETURNING id`, claimed.endpoint.id)
        if (!titled && !resumed) return { ...claimed, subagent: true as const }
        return { ...claimed, endpoint: this.view(this.byId(claimed.endpoint.id)!), subagent: true as const }
      }
      const bound = scope.grant === null && !scope.exact ? this.boundGrant(scope, fields.process) : undefined
      if (bound) Object.assign(scope, { grant: bound.token_hash, handle: bound.name ?? wanted, ...(bound.name ? { derived: false } : {}) })
      const alias = scope.exact ? this.exactAlias(wanted) : undefined
      if (alias) scope.handle = alias.handle
      const claimed = this.claimRow(scope.handle, harness, fields, options.transient === true, scope)
      if (alias && claimed.endpoint.id !== alias.id) throw new RelayError("unauthorized", `${wanted} is reserved`)
      const rehomed = options.transient === true && !scope.exact ? this.rehome(claimed.endpoint.id, harness, fields, scope) : undefined
      const handedOff =
        claim.harness_handoff === true && !scope.exact && !rehomed
          ? this.handOff(claimed.endpoint.id, harness, fields, claimed.created === true, under)
          : undefined
      const placed =
        rehomed || handedOff
          ? { ...claimed, endpoint: this.view(this.byId(claimed.endpoint.id)!), ...(rehomed ? { rehomed } : {}), ...(handedOff ? { handedOff } : {}) }
          : claimed
      if (under !== null) return this.claimUnder(placed, under)
      if (options.transient !== true && !scope.exact)
        this.sql.all(`UPDATE endpoints SET link_under = NULL WHERE id = ? AND link_under IS NOT NULL`, placed.endpoint.id)
      return placed
    })
  }

  /**
   * a background hand-off's claim: the harness moved session `fields.harness_origin` to a background process of its own, whose auto-named
   * endpoint `id` was created after the origin's. The origin's endpoint is taken over as a rehome takes it, also while its old harness process
   * still holds it, unless that process is busy: its hooks reported since `id` was created, or, at the claim that created `id`, within
   * ${LIMITS.restartGraceS} s before it. A refusal keeps the claim as it is, audited `handoff_refused`; the retired id, whose connections the
   * broker closes
   */
  private handOff(
    id: string,
    harness: string,
    fields: { harness_session: string | null; harness_origin: string | null },
    created: boolean,
    under: string | null = null,
  ): { from: string; retired: string } | undefined {
    const row = this.byId(id)
    const origin = fields.harness_origin
    if (!row || origin === null || fields.harness_session === null || fields.harness_session === origin) return undefined
    if (row.kind !== "agent" || row.named !== null || row.harness_origin !== origin || row.session?.startsWith("sub:") || !this.localRow(row)) return undefined
    const now = this.now()
    const held = this.sql
      .all<EndpointRow>(
        `SELECT * FROM endpoints WHERE kind = 'agent' AND harness_session = ? AND id != ? AND created_at < ? AND (session IS NULL OR substr(session, 1, 4) != 'sub:')
         AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' ORDER BY named IS NULL, COALESCE(last_seen, created_at) DESC`,
        origin,
        row.id,
        row.created_at,
      )
      .find((held) => this.localRow(held) && !revivable(held) && (harnessFits(held.harness, harness) || sameProvider(held.harness, harness)))
    if (!held || busySince(held, row.created_at, created, now)) return undefined
    const from = row.handle
    if (under !== null && this.namesOrBelow(under, held)) {
      this.audit("handoff_refused", row.id, null, { from, to: held.handle, code: "scope_refused" })
      return undefined
    }
    try {
      this.tx(() => {
        this.sql.all(
          `UPDATE endpoints SET harness_session = ?, harness_transcript = CASE WHEN harness_session = ? THEN harness_transcript END WHERE id = ?`,
          fields.harness_session,
          fields.harness_session,
          row.id,
        )
        this.retake(this.byId(row.id)!, held, false)
      })
    } catch (error) {
      if (!(error instanceof RelayError)) throw error
      this.audit("handoff_refused", row.id, null, { from, to: held.handle, code: error.code })
      return undefined
    }
    this.audit("handoff", row.id, null, { from, to: held.handle, retired: held.id })
    return { from, retired: held.id }
  }

  /** whether the address `under` names `row` or an endpoint below it */
  private namesOrBelow(under: string, row: EndpointRow): boolean {
    try {
      const parent = this.resolve(under)
      return parent.id === row.id || this.ancestorsOf(parent).includes(row.id)
    } catch (error) {
      if (error instanceof RelayError) return false
      throw error
    }
  }

  /**
   * a hook's claim from the harness process holding its auto-named endpoint `id`, reporting harness session `fields.harness_session` that
   * endpoint does not hold yet (a session resumed in process): the released endpoint {@link resumable} would take back for that session, else
   * for `fields.harness_origin`, is taken over by `id`, which takes its handle, whether it was named, and its title while its own is inferred.
   * A named endpoint keeps its name. A refusal keeps the claim as it is, audited `rehome_refused`
   */
  private rehome(
    id: string,
    harness: string,
    fields: { cwd: string | null; process: string | null; harness_session: string | null; harness_origin: string | null },
    scope: ClaimScope,
  ): { from: string } | undefined {
    const row = this.byId(id)
    const session = fields.harness_session
    const admitted = scope.probe?.admitted
    const process = admitted?.id === id ? admitted.process : fields.process
    if (!row || session === null || process === null || row.process === null || !sameHarness(row.process, process)) return undefined
    if (row.kind !== "agent" || row.named !== null || row.harness_session === session || row.session?.startsWith("sub:") || !this.localRow(row))
      return undefined
    const now = this.now()
    const find = (of: string | null) => (of === null ? undefined : this.resumable(harness, of, scope, fields, now, false, row))
    const viaSession = find(session)
    const held = viaSession ?? find(fields.harness_origin)
    if (!held) return undefined
    const from = row.handle
    try {
      this.tx(() => {
        this.sql.all(
          `UPDATE endpoints SET harness_session = ?, harness_transcript = ? WHERE id = ?`,
          session,
          held.harness_session === session ? held.harness_transcript : null,
          row.id,
        )
        this.retake(this.byId(row.id)!, held, false)
      })
    } catch (error) {
      if (!(error instanceof RelayError)) throw error
      this.audit("rehome_refused", row.id, null, { from, to: held.handle, code: error.code })
      return undefined
    }
    this.audit("rehome", row.id, null, { from, to: held.handle, retired: held.id, by: viaSession ? "session" : "origin" })
    return { from }
  }

  /**
   * `row` takes over `held`, a released local agent, and its handle: whether it was named, and its title while `row`'s own is inferred. An
   * agent's own spawned child is refused unless the policy lets agents rename themselves; the id of the row retired
   */
  private retake(row: EndpointRow, held: EndpointRow, byHuman: boolean): string {
    if (!byHuman && row.parent_ep !== null && this.policy?.defaults?.rename !== "self")
      throw new RelayError("scope_refused", "a spawned agent's name is set by its spawner")
    const retired = this.takeOver(row, held, byHuman ? "human" : "session")
    this.moveHandle(row, held.handle)
    const inferred = row.title === null || row.title === row.title_auto
    this.sql.all(
      `UPDATE endpoints SET named = ?, title = CASE WHEN ? THEN ? ELSE title END, title_auto = CASE WHEN ? THEN ? ELSE title_auto END WHERE id = ?`,
      held.named,
      inferred ? 1 : 0,
      held.title,
      inferred ? 1 : 0,
      held.title_auto,
      row.id,
    )
    return retired
  }

  /**
   * links a claimed root under `under` as a join under does. A refusal keeps the claim as a root and the request pending on the row, audited
   * `claim_under_refused` when it is new or its reason changed, and {@link retryUnder} tries it again
   */
  private claimUnder<T extends { endpoint: EndpointView }>(claimed: T, under: string): T & { linkRefused?: LinkPending } {
    const me = this.mustEndpoint(claimed.endpoint.id)
    if (me.kind !== "agent" || !this.localRow(me)) return claimed
    if (me.parent_ep !== null || me.parent_addr !== null) {
      if (me.link_under !== null) this.sql.all(`UPDATE endpoints SET link_under = NULL WHERE id = ?`, me.id)
      return claimed
    }
    const refused = this.tryUnder(me, under)
    return { ...claimed, endpoint: this.view(this.byId(me.id)!), ...(refused ? { linkRefused: refused.pending } : {}) }
  }

  /** links `me`, a local root, under `under`; the pending request it keeps when refused, and whether its reason is new */
  private tryUnder(me: EndpointRow, under: string): { pending: LinkPending; changed: boolean } | undefined {
    try {
      const parent = this.resolve(under)
      if (!this.mayLinkUnder(me, parent)) throw unreachable(under)
      this.link(me, parent, { by: this.address(me), auth: "session" })
    } catch (error) {
      if (!(error instanceof RelayError)) throw error
      const pending: LinkPending = { under, code: error.code, message: error.message }
      const text = JSON.stringify(pending)
      const changed = me.link_under !== text
      if (changed) {
        this.sql.all(`UPDATE endpoints SET link_under = ? WHERE id = ?`, text, me.id)
        this.audit("claim_under_refused", me.id, null, { target: this.address(me), under, code: error.code })
      }
      return { pending, changed }
    }
    if (me.link_under !== null) this.sql.all(`UPDATE endpoints SET link_under = NULL WHERE id = ?`, me.id)
    return undefined
  }

  /**
   * whether `me`, a root, may link under `parent`: it may message the agent, or, with no rules or caps of its own, only its default reach
   * stops it while it may message the root of the agent's tree, the agent's inbound rules admit it and the policy does not refuse it
   */
  private mayLinkUnder(me: EndpointRow, parent: EndpointRow): boolean {
    if (parent.kind !== "agent" || this.mayMessage(me, parent)) return true
    if (hasScope(this.nodeOf(me))) return false
    const top = this.ancestorsOf(parent).at(-1)
    const root = top === undefined ? undefined : this.byId(top)
    if (root?.kind !== "agent" || !this.mayMessage(me, root)) return false
    if (policyRefusal(this.policy, this.subjectOf(me), this.subjectOf(parent), this.policyBound) !== null) return false
    const world = this.scopeWorld()
    return admits(world, world.node(parent.id) ?? this.nodeOf(parent), "in", world.node(me.id) ?? this.nodeOf(me)).ok
  }

  /**
   * the claims' pending links under a parent tried again, as when the parents of other machines arrive: the endpoints linked now, and those
   * still refused for a new reason. A row that got a parent another way, or is no local agent, drops its request
   */
  retryUnder(): { linked: { address: string; parent: string }[]; refused: { address: string; pending: LinkPending }[] } {
    return this.scopeTx(() => {
      const linked: { address: string; parent: string }[] = []
      const refused: { address: string; pending: LinkPending }[] = []
      for (const row of this.sql.all<EndpointRow>(`SELECT * FROM endpoints WHERE link_under IS NOT NULL`)) {
        const pending = linkPending(row.link_under)
        if (!pending || row.kind !== "agent" || !this.localRow(row) || row.parent_ep !== null || row.parent_addr !== null) {
          this.sql.all(`UPDATE endpoints SET link_under = NULL WHERE id = ?`, row.id)
          continue
        }
        const result = this.tryUnder(row, pending.under)
        if (!result) linked.push({ address: this.address(row), parent: this.parentAddress(this.byId(row.id)!) })
        else if (result.changed) refused.push({ address: this.address(row), pending: result.pending })
      }
      return { linked, refused }
    })
  }

  /** the link under a parent the endpoint's claim asked for and is still refused, for whoami */
  linkPendingOf(endpoint: string): { link_pending?: LinkPending } {
    const row = this.byId(endpoint)
    const pending = row && row.parent_ep === null && row.parent_addr === null ? linkPending(row.link_under) : undefined
    return pending ? { link_pending: pending } : {}
  }

  /** a claim's own rules per direction, as its `scope`, `allow`, `in` and `out` expand */
  protected claimRules(claim: Claim): ScopeRules {
    const rules: ScopeRules = {}
    for (const [dir, list] of Object.entries(expandRules(this.ruleParams(claim), this.defaults().symmetric)) as [ScopeDirection, string[] | null][])
      if (list) rules[dir] = list
    return rules
  }

  /**
   * the endpoint a subagent claim goes under: the claim's session's, else its lineage endpoint, when the claim is a hook of the harness process
   * holding it; any other is refused, audited
   */
  private subagentRoot(scope: ClaimScope, harness: string, session: string | null, process: string | null, transient: boolean): EndpointRow {
    const held =
      session === null
        ? undefined
        : one<EndpointRow>(
            this.sql,
            `SELECT * FROM endpoints WHERE kind = 'agent' AND harness = ? AND session = ? AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'`,
            harness,
            session,
          )
    const root = held ?? this.lineageParent(scope.lineage)
    if (transient && process !== null && root && root.process !== null && root.harness === harness && sameHarness(root.process, process)) return root
    const error = new RelayError("unauthorized", "a subagent claim comes only from a hook of the harness process that holds its lineage endpoint")
    this.deferred.set(error, { endpoint: root?.id ?? null, detail: { target: scope.handle, reason: "subagent claim from another process" } })
    throw error
  }

  /**
   * the grant a spawner bound to its own process for the nearest lineage key that has one: unspent, issued by the claim's lineage parent
   * (the human when it has none) and placing the claim, or spent by the endpoint of the claim's own harness process, which re-claims it.
   * A claim whose lineage lacks the key never takes it, so a grant bound to a key outside the issuer's own tree places nothing
   */
  private boundGrant(scope: ClaimScope, process: string | null): GrantRow | undefined {
    if (this.defaults().verifyLineage === true) return undefined
    const now = this.now()
    const parent = this.lineageParent(scope.lineage)
    const issuedHere = (grant: GrantRow): boolean => (parent ? grant.issuer === parent.id : this.byId(grant.issuer)?.kind === "human")
    for (const key of scope.lineage) {
      if (!PROCESS_KEY.test(key)) continue
      const rows = this.sql.all<GrantRow>(
        `SELECT * FROM grants WHERE bound_process = ? AND revoked_at IS NULL AND (used_by IS NOT NULL OR expires_at > ?) ORDER BY created_at DESC, rowid DESC`,
        key,
        now,
      )
      if (!rows.length) continue
      return rows.find((grant) => {
        if (grant.used_by === null)
          return issuedHere(grant) && !this.placement({ ...scope, grant: grant.token_hash, handle: grant.name ?? scope.handle }, now).refused
        const spender = this.byId(grant.used_by)
        return process !== null && spender?.process != null && sameHarness(spender.process, process)
      })
    }
    return undefined
  }

  private claimRow(
    wanted: string,
    harness: string,
    fields: {
      model: string | null
      cwd: string | null
      parent: string | null
      labels: string
      session: string | null
      process: string | null
      harness_session?: string | null
      harness_origin?: string | null
    },
    transient: boolean,
    scope: ClaimScope = { handle: wanted, lineage: [], grant: null, rules: {}, groups: [], cwd: fields.cwd },
  ): { endpoint: EndpointView; token?: string; created?: true; superseded?: true } {
    const now = this.now()
    this.endExited(now)
    const ticketed = !transient && scope.ticket !== undefined ? this.ticketed(scope.ticket, harness) : undefined
    const bare = transient && fields.session !== null && BARE_PID_KEY.test(fields.session)
    let surfaced = transient || ticketed ? undefined : this.surfacedRow(harness, fields, scope)
    let row =
      surfaced ??
      (fields.session && !ticketed
        ? one<EndpointRow>(
            this.sql,
            `SELECT * FROM endpoints WHERE kind = 'agent' AND (harness = ? OR ${GENERIC_SQL})
           AND (session = ? OR (? = 1 AND substr(session, 1, ?) = ? AND (connections = 0 OR hook_seen >= ?)))
           AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' ORDER BY COALESCE(last_seen, created_at) DESC LIMIT 1`,
            harness,
            fields.session,
            bare ? 1 : 0,
            fields.session.length + 1,
            `${fields.session}:`,
            now - LIMITS.hookOnlineS * 1000,
          )
        : undefined)
    const original = fields
    const literalId = row && row.process !== null && row.process === original.process ? row.id : undefined
    const attempt =
      scope.probe && !scope.probe.literalOnly && !scope.exact && !scope.subagent && !scope.ticket && harness === "claude-code"
        ? this.beginSession(scope.probe, transient ? "hook" : "claim", fields.process, fields.session, fields.harness_session ?? null, scope.processKey)
        : undefined
    const alternative = !row && attempt ? this.resolveInstance(attempt) : undefined
    if (alternative) scope.resolved = alternative
    const effective = (held: EndpointRow) =>
      held.id === alternative?.id ? { ...original, process: held.process, session: original.session ? held.process : null } : original
    if (alternative) {
      const proposed = effective(alternative)
      if (!transient) {
        const held = this.surfacedRow(harness, proposed, scope)
        if (held?.id === alternative.id) surfaced = held
      }
      if (surfaced?.id === alternative.id || (proposed.session && proposed.session === alternative.session)) {
        row = alternative
        fields = proposed
      }
    }
    const reviving =
      row &&
      revivable(row) &&
      this.localRow(row) &&
      row.connections === 0 &&
      !this.otherSurface(row, fields, scope) &&
      !storedElsewhere(row, fields, this.olderSurface(scope, transient), false)
        ? row
        : undefined
    if (row && !transient && row.token_hash === null && row.session === fields.session) scope.hooks = row
    let session = surfaced ? surfaced.session : fields.session
    let stopBlocks: number | null = null
    let moved: number[] = []
    let exactFrom: EndpointRow | undefined
    let receiptFrom: EndpointRow | undefined
    let returning: string | undefined
    let back: EndpointRow | undefined
    let hooksLeft = ticketed ? this.ticketHooks(ticketed, harness, fields) : undefined
    if (hooksLeft) ({ moved, stopBlocks, receiptFrom } = this.leaveHooks(hooksLeft, ticketed!.id, scope.probe))
    const pair = attempt && !transient && attempt.before.length >= 2 ? this.sessionPairBefore(attempt) : undefined
    const direct = pair && pair.hook.id === row?.id && pair.key === fields.session ? pair : undefined
    const open = !row || presenceOf(row, now) === "offline"
    let superseded = row && !transient && !open ? this.supersedes(row, harness, fields, scope, !!ticketed) : false
    if (row && direct && attempt && (row.named !== null || !this.resumedFor(wanted, harness, scope, fields, now, row))) {
      superseded = this.supersedes(direct.tool, harness, { ...fields, process: direct.tool.process }, scope, false) || superseded
      attempt.direct = direct
    } else if (row && presenceOf(row, now) === "offline") {
      this.sql.all(`UPDATE endpoints SET session = NULL WHERE id = ?`, row.id)
      row = undefined
    } else if (
      row &&
      !transient &&
      !superseded &&
      !((sameProcess(row, fields.process) || (row.handle === wanted && reclaims(row, fields.process))) && !this.otherSurface(row, fields, scope))
    ) {
      row = undefined
      session = null
    } else if (row && !superseded && !reviving && !transient && row.token_hash === null && row.named === null && row.handle !== wanted) {
      const hooks = row
      back = scope.exact ? undefined : this.resumedFor(wanted, harness, scope, original, now, hooks)
      let settled = back !== undefined || row.handle.startsWith(`${wanted.slice(0, 58)}-`)
      if (back) {
        hooksLeft = hooks
        ;({ moved, stopBlocks, receiptFrom } = this.leaveHooks(hooks, back.id, scope.probe))
        row = undefined
      }
      for (let n = 1; n < (scope.exact ? 2 : 1000) && !settled; n++) {
        const handle = n === 1 ? wanted : `${wanted.slice(0, 58)}-${n}`
        const held = this.byHandle(handle)
        if (!held && this.aliasTarget(handle)) continue
        if (!held) {
          const reconcile = this.policy?.groups?.length && this.groupAuthorityChange(hooks.id, true)
          this.sql.all(`UPDATE endpoints SET handle = ? WHERE id = ?`, handle, hooks.id)
          if (reconcile) reconcile()
          settled = true
        } else if (
          held.kind === "agent" &&
          (!revivable(held) || this.grantRevives(held, scope, harness, now)) &&
          this.released(held, now) &&
          harnessFits(held.harness, harness)
        ) {
          if (
            this.proven(held, n, scope, { harness, ...original }, hooks) &&
            this.returns(held, this.placement(scope, now, undefined, hooks).parent, scope, { harness, ...original }, hooks)
          ) {
            ;({ moved, stopBlocks, receiptFrom } = this.leaveHooks(hooks, held.id, scope.probe))
            returning = held.id
            row = undefined
            settled = true
          }
        }
        if (
          held &&
          !settled &&
          held.kind === "agent" &&
          held.connections === 0 &&
          !revivable(held) &&
          (held.last_seen ?? held.created_at) < now - LIMITS.handleBoundS * 1000
        ) {
          this.retireStale(held.id)
          n--
        }
      }
      if (!settled && scope.exact) {
        row = undefined
        exactFrom = hooks
      }
    } else if (row && transient) session = row.session
    if (!row && fields !== original) {
      fields = original
      if (session) session = original.session
    }
    const resumed =
      ticketed ??
      reviving ??
      back ??
      (!row && open && !scope.exact && !scope.subagent
        ? ((fields.harness_session ? this.resumable(harness, fields.harness_session, scope, fields, now, transient) : undefined) ??
          (fields.harness_origin ? this.resumable(harness, fields.harness_origin, scope, fields, now, false) : undefined))
        : undefined)
    if (resumed) {
      row = resumed
      fields = effective(row)
      session = fields.session
      const byOrigin =
        !reviving &&
        fields.harness_origin &&
        row.harness_session === fields.harness_origin &&
        fields.harness_session &&
        fields.harness_session !== fields.harness_origin
      if (harness === "claude-code" && (ticketed || (byOrigin && this.namedOrGranted(row)))) {
        const reported = fields.harness_session ?? hooksLeft?.harness_session
        if (reported && reported !== row.harness_session)
          this.sql.all(
            `UPDATE endpoints SET harness_session = ?, harness_transcript = ? WHERE id = ?`,
            reported,
            hooksLeft?.harness_session === reported ? hooksLeft.harness_transcript : null,
            row.id,
          )
        if (hooksLeft?.harness_transcript) this.sql.all(`UPDATE endpoints SET harness_transcript = NULL WHERE id = ?`, hooksLeft.id)
      }
    }
    if (!row && scope.joinOnly) throw new RelayError("not_found", "this session has no endpoint yet: its tool surface makes it")
    let joined = row !== undefined && !resumed
    const foreignHook = transient && joined && row?.process != null && (fields.process === null || !sameHarness(row.process, fields.process))
    const bySession = joined && !foreignHook && row!.token_hash === null
    let own = false
    let live = false
    let created = false
    for (let n = 1; n < (scope.exact ? 2 : 1000) && !row; n++) {
      const handle = n === 1 ? wanted : `${wanted.slice(0, 58)}-${n}`
      const held = this.byHandle(handle)
      const claimant = held ? effective(held) : original
      if (!held && this.aliasTarget(handle)) continue
      if (!held) {
        const id = newId("ep", now)
        this.sql.all(`INSERT INTO endpoints (id, handle, kind, harness, labels, created_at) VALUES (?, ?, 'agent', ?, '{}', ?)`, id, handle, harness, now)
        row = this.byId(id)
        created = true
      } else if (
        held.kind === "agent" &&
        (!revivable(held) || (!transient && this.grantRevives(held, scope, harness, now))) &&
        ((held.connections === 0 && this.released(held, now)) || (!transient && this.outlived(held))) &&
        harnessFits(held.harness, harness) &&
        (revivable(held) || !otherSession(held, claimant.harness_session, claimant.process)) &&
        !storedElsewhere(
          held,
          claimant,
          this.olderSurface(scope, transient),
          scope.derived === true && scope.grant === null && !scope.exact && !scope.subagent,
        ) &&
        held.id !== scope.subagent?.root &&
        !(scope.subagent && held.session?.startsWith("sub:") && held.session !== fields.session)
      ) {
        const mine = transient && held.process !== null && claimant.process !== null && sameHarness(held.process, claimant.process)
        const ended =
          held.hook_ended !== null ||
          (held.last_seen ?? held.created_at) < now - LIMITS.restartGraceS * 1000 ||
          (held.process !== null && !this.running(held.process))
        if (
          held.id === returning ||
          ((!transient || mine || ended) &&
            this.proven(held, n, scope, { harness, ...claimant }) &&
            this.returns(held, this.placement(scope, now).parent, scope, { harness, ...claimant }))
        ) {
          row = held
          fields = claimant
          if (session) session = fields.session
          own = mine
        }
      } else if (
        scope.exact &&
        held.kind === "agent" &&
        !revivable(held) &&
        held.process === null &&
        held.session === null &&
        harnessFits(held.harness, harness) &&
        this.restarts(held, this.placement(scope, now).parent, null)
      ) {
        row = held
        joined = true
        live = presenceOf(held, now) !== "offline"
      }
      if (
        held &&
        !row &&
        held.kind === "agent" &&
        held.connections === 0 &&
        !revivable(held) &&
        (held.last_seen ?? held.created_at) < now - LIMITS.handleBoundS * 1000
      ) {
        this.retireStale(held.id)
        n--
      }
    }
    const held = !row && scope.exact ? this.byHandle(wanted) : undefined
    const rehome = held ? this.rehomes(held, harness, scope, now) : undefined
    const refusal =
      held && !rehome?.placed ? this.exactRefusal(held, wanted, harness, now, () => this.shellPlace(held, scope, now, original.harness_session)) : undefined
    if (rehome) row = held
    if (!row) {
      if (refusal) throw refusal
      if (scope.exact) throw new RelayError("unauthorized", `${wanted} is reserved`)
      throw new RelayError("invalid_params", `no free handle for ${wanted}`)
    }
    if (exactFrom && exactFrom.id !== row.id) ({ moved, stopBlocks, receiptFrom } = this.leaveHooks(exactFrom, row.id, scope.probe))
    const fresh = created || joined || resumed ? null : revivable(row) ? "grant" : this.incarnates(row, scope, fields.process, now)
    if (attempt && !created) {
      // The selected endpoint may be joining the process cohort for the first time.
      if (fresh || foreignHook || !sessionAgent(row) || (!transient && row.process !== null && row.process !== fields.process)) delete scope.probe!.attempt
      else {
        if (row.process !== attempt.process && !attempt.before.some((other) => other.id === row!.id)) attempt.before.push(row)
        if (!attempt.direct && pair?.hook.id === row.id && pair.key === fields.session) {
          superseded = this.supersedes(pair.tool, harness, { ...fields, process: pair.tool.process }, scope, false) || superseded
          attempt.direct = pair
        }
      }
    }
    const admitted = scope.probe?.attempt
    if (admitted && row.id === alternative?.id && fields !== original && row.process && row.process !== original.process) {
      if (!transient && !surfaced && !admitted.evidence?.skew && original.process && session === fields.process) {
        scope.probe!.aligned = { id: row.id, from: row.process, to: original.process }
        fields = original
        session = original.session
      } else scope.probe!.admitted = { id: row.id, process: row.process }
    }
    const token = transient || live ? undefined : `kre_${randomHex(32)}`
    const field = (column: string) => (transient || ticketed ? `COALESCE(?, ${column})` : "?")
    const keep = (transient && (joined || own)) || live
    const acceptedHarness = keptHarness(row.harness, harness)
    const acceptedProcess = keep ? (row.process ?? fields.process) : fields.process
    const processKey = this.acceptedKey(row, admitted, acceptedProcess, created || row.id === literalId)
    const hook = hookForTransfer(scope.probe?.attempt, row.id, session)
    const previous = row.session ?? row.session_key
    const thread = fields.harness_session ?? null
    const aligned = scope.probe?.aligned?.id === row.id
    const changed = !created && (!!fresh || (!aligned && (row.process !== acceptedProcess || previous !== session)))
    if (!foreignHook) this.bindReports(row, acceptedProcess, session, transient ? null : thread, changed, receiptFrom)
    const labels = ticketed || (transient && fields.labels === "{}") ? null : fields.labels
    const reconcile =
      this.policy?.groups?.length && (acceptedHarness !== row.harness || (labels !== null && labels !== row.labels)) && this.groupAuthorityChange(row.id)
    this.sql.all(
      `UPDATE endpoints SET harness = ?, model = ${field("model")}, cwd = ${field("cwd")}, parent = ${field("parent")}, labels = ${field("labels")}, session = ?,
       harness_origin = ${field("harness_origin")},
       process_key = ?, process = ${keep ? "COALESCE(process, ?)" : "?"}, token_hash = ${keep ? "token_hash" : "?"}, connections = connections + ?, last_seen = ?,
       hook_seen = CASE WHEN ? IS NOT NULL AND (hook_ended IS NULL OR hook_ended < ?) THEN ? ELSE hook_seen END,
       hook_turn = CASE WHEN ? THEN ? WHEN ? OR hook_seen IS NULL OR (? IS NOT NULL AND session IS NOT ?) OR hook_turn <= reset_at THEN NULL ELSE hook_turn END,
       hook_owned = CASE WHEN ? THEN ? WHEN process IS NOT ? THEN NULL ELSE hook_owned END,
       stop_blocks = CASE WHEN ? IS NOT NULL THEN ? WHEN ? IS NOT NULL AND session IS NOT ? THEN 0 ELSE stop_blocks END,
       briefed = CASE WHEN ? IS NOT NULL AND session IS NOT ? THEN NULL ELSE briefed END, introduced = CASE WHEN ? IS NOT NULL AND session IS NOT ? THEN NULL ELSE introduced END,
       directive_holds = CASE WHEN ? IS NOT NULL AND session IS NOT ? THEN NULL ELSE directive_holds END,
       surface = CASE WHEN ? = 1 THEN ? ELSE surface END WHERE id = ?`,
      acceptedHarness,
      fields.model,
      fields.cwd,
      fields.parent,
      labels,
      hook?.session && this.sessionOf(hook.id) === session ? null : session,
      fields.harness_origin ?? null,
      processKey,
      fields.process,
      ...(keep ? [] : [token ? this.hash(token) : null]),
      transient ? 0 : 1,
      now,
      transient ? now : null,
      now - LIMITS.hookEndedGraceS * 1000,
      now,
      scope.subagent ? 1 : 0,
      scope.subagent?.stop ? null : now,
      fresh ? 1 : 0,
      session,
      session,
      transient && !foreignHook && (!acceptedProcess || (fields.process && sameHarness(acceptedProcess, fields.process))) ? 1 : 0,
      now,
      acceptedProcess,
      stopBlocks,
      stopBlocks,
      session,
      session,
      session,
      session,
      session,
      session,
      session,
      session,
      !transient && !scope.exact && !scope.subagent ? 1 : 0,
      scope.instance === undefined ? null : (fields.harness_session ?? null),
      row.id,
    )
    if (reconcile) reconcile()
    if (!transient && fields.cwd !== null) this.sql.all(`UPDATE grants SET spent_cwd = ? WHERE used_by = ?`, fields.cwd, row.id)
    if (!(transient && joined)) {
      const sub = scope.subagent ? { subagent: scope.subagent.type ?? "agent", parent: this.addressOf(scope.subagent.root) } : {}
      this.audit("claim", row.id, null, {
        handle: row.handle,
        harness,
        ...(joined ? { joined: true } : {}),
        ...(resumed ? { resumed: true } : {}),
        ...(transient ? { transient: true } : {}),
        ...(superseded ? { superseded: true } : {}),
        ...sub,
      })
    }
    if (rehome) this.audit("claim_rehome", row.id, null, { target: this.address(row), parent: this.address(rehome.parent) })
    if (fresh) this.reset(row, scope, fresh, moved, now)
    if (session && !foreignHook && localAgent(row)) {
      this.clearOtherBindings("session", session, acceptedHarness, row.id, hook?.id)
      if (!scope.subagent && !session.startsWith("sub:")) {
        this.clearOtherBindings("session_key", session, acceptedHarness, row.id, hook?.id)
        this.sql.all(`UPDATE endpoints SET session_key = ? WHERE id = ?`, session, row.id)
      }
    }
    if (created || fresh === "grant") this.place(this.byId(row.id)!, scope, now)
    else if (rehome?.placed) {
      const placed = this.byId(row.id)!
      this.place(placed, { ...scope, rules: json<ScopeRules>(placed.rules, scope.rules) }, now)
    } else if (scope.grant !== null) this.redeem(this.byId(row.id)!, scope, now, bySession)
    if (rehome && !rehome.placed) {
      const me = this.byId(row.id)!
      try {
        if (!this.mayLinkUnder(me, rehome.parent)) throw unreachable(this.address(rehome.parent))
        this.link(me, rehome.parent, { by: this.address(me), auth: "session" })
      } catch (error) {
        if (error instanceof RelayError) throw refusal!
        throw error
      }
    }
    if (scope.grant !== null) this.takePending(row.id)
    if (!transient) this.wakeDone(row.id, "claim")
    return {
      endpoint: this.view(this.byId(row.id)!),
      ...(token ? { token } : {}),
      ...(created ? { created: true as const } : {}),
      ...(superseded ? { superseded: true as const } : {}),
    }
  }

  /**
   * whether a connecting claim takes the live `row` its session holds from the older tool surfaces of its harness session (rule 1): a tool
   * surface's claim with an instance, a harness session and a full harness-instance key, neither exact, a subagent's nor ticketed, of the
   * row's harness and its very harness instance, where the row's hooks reported that harness session or a surface holding it claimed with
   * it. A claim with no instance that such a surface holds the row for is refused `superseded`: it is an older surface of that session
   */
  private supersedes(
    row: EndpointRow,
    harness: string,
    fields: { process: string | null; harness_session?: string | null },
    scope: ClaimScope,
    ticketed: boolean,
  ): boolean {
    const session = fields.harness_session ?? null
    if (scope.exact || scope.subagent || ticketed || session === null || fields.process === null || !PROCESS_KEY.test(fields.process)) return false
    if (row.kind !== "agent" || row.process !== fields.process || row.harness !== harness) return false
    const surfaces = (scope.surfaces?.(row.id) ?? []).filter((surface) => surface.process === fields.process && surface.harness_session !== null)
    if (scope.instance === undefined) {
      if (row.surface === session || surfaces.some((surface) => surface.harness_session === session))
        throw new RelayError("superseded", `a newer tool surface of this session holds ${this.address(row)}`)
      return false
    }
    if (row.connections === 0) return false
    if (surfaces.length) return surfaces.some((surface) => surface.harness_session === session)
    return (row.surface ?? row.harness_session) === session
  }

  /**
   * whether `row` is another harness session's of the claim's harness instance: the tool surfaces of that instance holding it recorded only
   * other sessions, or, with none recorded, it stored another one that its hooks did not report as the claim's since
   */
  private otherSurface(row: EndpointRow, fields: { process: string | null; harness_session?: string | null }, scope: ClaimScope): boolean {
    const session = fields.harness_session ?? null
    if (session === null || fields.process === null) return false
    const surfaces = (scope.surfaces?.(row.id) ?? []).filter((surface) => surface.process === fields.process && surface.harness_session !== null)
    if (surfaces.length) return !surfaces.some((surface) => surface.harness_session === session)
    return row.surface !== null && row.surface !== session && row.harness_session !== session
  }

  /**
   * the live endpoint a tool surface of the claim's harness instance holds with the claim's harness session, for a tool surface's claim: its
   * session's own endpoint even where the session key names another session's, as in a process that hosts several
   */
  private surfacedRow(harness: string, fields: { process: string | null; harness_session?: string | null }, scope: ClaimScope): EndpointRow | undefined {
    const session = fields.harness_session ?? null
    if (scope.instance === undefined || scope.exact || scope.subagent || session === null || fields.process === null || !PROCESS_KEY.test(fields.process))
      return undefined
    for (const id of scope.holders?.(fields.process, session) ?? []) {
      const row = this.byId(id)
      if (row && row.kind === "agent" && row.connections > 0 && row.process === fields.process && row.harness === harness) return row
    }
    return undefined
  }

  /** whether the claim is a connecting one with no instance, as an older tool surface makes it */
  private olderSurface(scope: ClaimScope, transient: boolean): boolean {
    return !transient && scope.instance === undefined && !scope.exact && !scope.subagent && scope.ticket === undefined
  }

  /** the harness-instance key an endpoint was last claimed from */
  processOf(id: string): string | null {
    return this.byId(id)?.process ?? null
  }

  /**
   * the auto-named endpoint the hooks of a ticketed claim's harness process registered before the claim, other than the ticketed row: it lets
   * go of the session for that row, as rule 1's hooks' endpoint does
   */
  private ticketHooks(ticketed: EndpointRow, harness: string, fields: { session: string | null; process: string | null }): EndpointRow | undefined {
    if (fields.session === null || fields.process === null) return undefined
    const row = one<EndpointRow>(
      this.sql,
      `SELECT * FROM endpoints WHERE kind = 'agent' AND (harness = ? OR ${GENERIC_SQL}) AND session = ? AND id != ? AND token_hash IS NULL AND named IS NULL
       AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' LIMIT 1`,
      harness,
      fields.session,
      ticketed.id,
    )
    return row && row.process !== null && sameHarness(row.process, fields.process) ? row : undefined
  }

  private namedOrGranted(row: EndpointRow): boolean {
    return row.named !== null || !!one(this.sql, `SELECT 1 FROM grants WHERE used_by = ? AND name = ? LIMIT 1`, row.id, row.handle)
  }

  /**
   * the row at the wanted handle that rule 6 takes back for a connecting claim's harness session, else its origin, once its hooks' endpoint
   * `hooks` lets go: a revivable row too, as a resumed session that forked under a new id takes back its stopped worker's name
   */
  private resumedFor(
    wanted: string,
    harness: string,
    scope: ClaimScope,
    fields: { cwd: string | null; process: string | null; harness_session?: string | null; harness_origin?: string | null },
    now: number,
    hooks: EndpointRow,
  ): EndpointRow | undefined {
    for (const of of [fields.harness_session, fields.harness_origin]) {
      const row = of ? this.resumable(harness, of, scope, fields, now, false) : undefined
      if (row && row.id !== hooks.id && row.handle === wanted) return row
    }
    return undefined
  }

  /**
   * the offline local row a claim of harness session `harnessSession` from a new harness process takes back, as a restart of that session:
   * of a fitting harness, no subagent's, and restarted where it sits or redeemed with its grant. A claim with a grant that row did not spend
   * is a new spawn and takes none. A named row first, then the latest seen. With `instead`, the endpoint the claim holds, never that one nor
   * one created after it, and restarted where it sits
   */
  private resumable(
    harness: string,
    harnessSession: string,
    scope: ClaimScope,
    fields: { cwd: string | null; process: string | null },
    now: number,
    transient: boolean,
    instead?: EndpointRow,
  ): EndpointRow | undefined {
    const rows = this.sql.all<EndpointRow>(
      `SELECT * FROM endpoints WHERE kind = 'agent' AND harness_session = ? AND connections = 0 AND (session IS NULL OR substr(session, 1, 4) != 'sub:')
       AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' ORDER BY named IS NULL, COALESCE(last_seen, created_at) DESC`,
      harnessSession,
    )
    const parent = !rows.length
      ? null
      : instead
        ? instead.parent_ep === null
          ? null
          : (this.byId(instead.parent_ep) ?? null)
        : this.placement(scope, now).parent
    const spender = scope.grant === null ? null : (this.spentGrant(scope)?.used_by ?? "")
    return rows.find((row) => {
      const process = row.id === scope.resolved?.id ? row.process : fields.process
      return (
        row.id !== instead?.id &&
        (instead === undefined || row.created_at <= instead.created_at) &&
        (spender === null || spender === row.id) &&
        !storedElsewhere(row, { harness_session: harnessSession, process }, this.olderSurface(scope, transient), false) &&
        this.localRow(row) &&
        (harnessFits(row.harness, harness) || sameProvider(row.harness, harness)) &&
        ((transient && revivable(row)) ||
          (this.released(row, now) && this.returns(row, parent, scope, { harness, ...fields, process, harness_session: harnessSession })))
      )
    })
  }

  /**
   * a local agent no connection holds whose session is offline, or whose harness process no longer runs: one a broker restart or a hook
   * that never ended shows idle a while, though nothing holds it
   */
  private released(row: EndpointRow, now: number): boolean {
    if (row.kind !== "agent" || row.connections > 0 || !this.localRow(row)) return false
    return presenceOf(row, now) === "offline" || (row.process !== null && !this.running(row.process))
  }

  /**
   * whether the claim's unspent grant respawns the revivable `held` under its name: the grant names `held`'s handle and places the claim
   * under `held`'s own parent, and `held` is a local row of a fitting harness whose session ended, no connection holding it and no harness
   * instance of it running. Its issuer reuses the name of its own sleeping child, as a new incarnation
   */
  private grantRevives(held: EndpointRow, scope: ClaimScope, harness: string, now: number): boolean {
    if (scope.grant === null || scope.exact || scope.subagent || !revivable(held) || held.parent_ep === null) return false
    if (held.connections > 0 || !this.localRow(held) || !harnessFits(held.harness, harness)) return false
    if (held.process !== null && this.running(held.process)) return false
    const placement = this.placement(scope, now, held)
    return placement.grant !== null && placement.grant.name === held.handle && placement.parent?.id === held.parent_ep
  }

  /**
   * a session's hook endpoint left for `to`: its unread mail moves there and it lets go of the session, the harness session it reported and
   * the harness process, so nothing takes it for that session's endpoint again and no lineage lands on it.
   * Returns the moved seqs, the stop budget and the prior row for receipt handover.
   */
  private leaveHooks(hooks: EndpointRow, to: string, probe?: SessionProbe): { moved: number[]; stopBlocks: number; receiptFrom: EndpointRow } {
    const moved = this.sql
      .all<{ seq: number }>(`UPDATE deliveries SET endpoint = ? WHERE endpoint = ? AND acked_at IS NULL RETURNING seq`, to, hooks.id)
      .map((d) => d.seq)
    this.sql.all(
      `UPDATE endpoints SET ${RESET_REPORTS}, process_key = NULL, session = NULL, session_key = NULL, hook_seen = NULL, harness_session = NULL, harness_transcript = NULL, harness_origin = NULL, process = NULL WHERE id = ?`,
      hooks.id,
    )
    if (probe) probe.releasedHook = hooks.id
    return { moved, stopBlocks: hooks.stop_blocks ?? 0, receiptFrom: hooks }
  }

  /**
   * whether a claim taking over `row` starts a new incarnation of it, and how: `grant` with an unspent grant that places it, `process` for any
   * other claim, a hook's too, both from a process other than `row`'s own harness process. That process re-claiming, a re-claim with the
   * grant the endpoint spent and one that {@link runsUnder} its process are restarts and keep its state
   */
  private incarnates(row: EndpointRow, scope: ClaimScope, process: string | null, now: number): "grant" | "process" | null {
    if (this.spentGrant(scope)?.used_by === row.id) return null
    if (process !== null && row.process !== null && sameHarness(row.process, process)) return null
    if (scope.grant !== null && this.placement(scope, now, row).grant !== null) return "grant"
    return this.runsUnder(row, scope.nearest) ? null : "process"
  }

  /**
   * whether the claimant's nearest harness process is `row`'s own, or, for a row no harness process holds (one only `--as` claimed), its
   * parent's: that agent's own shells (its in-process subagents' too) acting as it or its child again. A process further up, such as the
   * harness that spawned the claimant's, never counts
   */
  private runsUnder(row: EndpointRow, nearest: string | undefined): boolean {
    if (nearest === undefined) return false
    if (row.process !== null) return row.process === nearest
    const parent = row.parent_ep === null ? undefined : this.byId(row.parent_ep)
    return parent?.process === nearest
  }

  /**
   * a new incarnation drops what reaches past the endpoint's caps: groups and the allowances with them, every widened entry, lifted
   * inherited caps, admin rows and the grants the earlier holder spent; replies to messages from before it are checked like any send. A
   * `grant` incarnation is a new spawn: it also drops every cap but the human's, its own rules, status, title and mail but the unread messages
   * the grant's issuer sent it since minting the grant (steers for the new run), and is placed afresh.
   * A `process` one keeps its narrowing caps and own rules, a cap only narrows, and its mail. The groups the earlier holder created pass to
   * the grant's issuer when it already stewards them (the human or an ancestor), else to the human
   */
  private reset(row: EndpointRow, scope: ClaimScope, kind: "grant" | "process", moved: number[], now: number): void {
    const groups = this.sql.all<{ name: string }>(`SELECT name FROM group_members WHERE endpoint = ? ORDER BY name`, row.id).map((r) => r.name)
    for (const name of groups) this.leave(name, row.id)
    const admins = this.sql.all<{ n: number }>(`SELECT COUNT(*) AS n FROM admins WHERE subject = ? AND revoked_at IS NULL`, row.id)[0]?.n ?? 0
    this.sql.all(`UPDATE admins SET revoked_at = ? WHERE subject = ? AND revoked_at IS NULL`, now, row.id)
    if (admins) this.objIdentityChanged([row.id])
    const caps = this.capsOf(this.byId(row.id)!)
      .caps.filter((cap) => kind === "process" || cap.by === "human")
      .map((cap) => ({ ...cap, sels: cap.sels.filter((entry) => entry.via === undefined || entry.via === cap.by) }))
    const stored = caps.length ? JSON.stringify({ caps, allow: {} }) : null
    if (kind === "process")
      this.sql.all(
        `UPDATE endpoints SET process_key = NULL, session_key = NULL, caps = ?, reset_at = ?, peek = NULL, wake = NULL, hold_ref = NULL WHERE id = ?`,
        stored,
        now,
        row.id,
      )
    else
      this.sql.all(
        `UPDATE endpoints SET process_key = NULL, session_key = NULL, rules = NULL, caps = ?, status_state = NULL, status_note = NULL, title = NULL, reset_at = ?, spawned_at = ?, peek = NULL, harness_session = NULL, harness_transcript = NULL, wake = NULL, hold_ref = NULL WHERE id = ?`,
        stored,
        now,
        now,
        row.id,
      )
    this.sql.all(`DELETE FROM peek_turns WHERE endpoint = ?`, row.id)
    // an open decision ends with the incarnation that asked it
    this.sql.all(`UPDATE messages SET answered_at = ? WHERE from_ep = ? AND decision IS NOT NULL AND answered_at IS NULL`, now, row.id)
    this.wakeDone(row.id, "reset")
    let dropped = 0
    if (kind === "grant") {
      const spawned = one<{ issuer: string; created_at: number }>(this.sql, `SELECT issuer, created_at FROM grants WHERE token_hash = ?`, scope.grant!)
      const deliveries = this.sql.all<{ seq: number; acked_at: number | null; from_ep: string; created_at: number }>(
        `SELECT d.seq, d.acked_at, m.from_ep, m.created_at FROM deliveries d JOIN messages m ON m.id = d.message_id WHERE d.endpoint = ?`,
        row.id,
      )
      for (const delivery of deliveries) {
        if (moved.includes(delivery.seq)) continue
        if (delivery.acked_at === null && delivery.from_ep === spawned?.issuer && delivery.created_at >= spawned.created_at) continue
        this.sql.all(`DELETE FROM deliveries WHERE seq = ?`, delivery.seq)
        if (delivery.acked_at === null) dropped++
      }
    }
    this.sql.all(`UPDATE grants SET revoked_at = COALESCE(revoked_at, ?) WHERE used_by = ? AND token_hash IS NOT ?`, now, row.id, scope.grant)
    const grant = kind === "grant" ? one<GrantRow>(this.sql, `SELECT issuer FROM grants WHERE token_hash = ?`, scope.grant!) : undefined
    const owned = this.sql.all<{ name: string }>(`SELECT name FROM groups WHERE owner = ? ORDER BY name`, row.id).map((r) => r.name)
    const steward = grant && (this.byId(grant.issuer)?.kind === "human" || this.ancestorsOf(row).includes(grant.issuer)) ? grant.issuer : this.humanId()
    if (owned.length) this.sql.all(`UPDATE groups SET owner = ? WHERE owner = ?`, steward, row.id)
    this.audit("scope_reset", row.id, null, {
      by: grant ? this.addressOf(grant.issuer) : this.address(row),
      target: this.address(row),
      reason: kind === "grant" ? "a new spawn took over the endpoint" : "another process took over the endpoint",
      groups,
      ...(admins ? { admins } : {}),
      ...(dropped ? { dropped } : {}),
      ...(owned.length ? { owned, owner: this.addressOf(steward) } : {}),
      before: {
        caps: json<ScopeCaps>(row.caps, { caps: [], allow: {} }),
        rules: json<ScopeRules>(row.rules, {}),
        status: row.status_state,
        note: row.status_note,
      },
    })
  }

  /**
   * the agent an exact claim with `under` that no other rule lets take `held` re-homes it under, as a new endpoint of the claim would sit
   * there: `held` is a root only `--as` claims held (a resume token, no trace of a harness session's hooks, process or waker,
   * {@link unplaced}, no child on another machine nor worker there), released and of a fitting harness, and the claim's own placement puts it
   * under that agent (`placed`) or nowhere, from where it links under it or the claim is refused
   */
  private rehomes(held: EndpointRow, harness: string, scope: ClaimScope, now: number): { parent: EndpointRow; placed: boolean } | undefined {
    if (scope.under === undefined || revivable(held) || held.hibernate !== null || held.token_hash === null) return undefined
    if (held.process !== null || held.session !== null || held.harness_session !== null || held.harness_origin !== null) return undefined
    if (held.hook_seen !== null || held.hook_ended !== null || held.wake !== null || held.wakers > 0) return undefined
    if (!this.released(held, now) || !this.unplaced(held)) return undefined
    if ((held.last_seen ?? held.created_at) < now - LIMITS.handleBoundS * 1000) return undefined
    if (
      one(
        this.sql,
        `SELECT 1 AS y WHERE EXISTS (SELECT 1 FROM endpoints WHERE parent_addr = ? OR substr(parent_addr, length(parent_addr) - length(?)) = ?)
         OR EXISTS (SELECT 1 FROM spawn_via WHERE spawner = ? AND ended_at IS NULL)`,
        held.handle,
        held.handle,
        `/${held.handle}`,
        held.id,
      )
    )
      return undefined
    if (!harnessFits(held.harness, harness) && !sameProvider(held.harness, harness)) return undefined
    const placement = this.placement(scope, now, held)
    if (placement.refused || placement.grant) return undefined
    let parent: EndpointRow
    try {
      parent = this.resolve(scope.under)
    } catch (error) {
      if (error instanceof RelayError) return undefined
      throw error
    }
    if (parent.kind !== "agent" || parent.id === held.id) return undefined
    if (placement.parent) return placement.parent.id === parent.id ? { parent, placed: true } : undefined
    return this.mayLinkUnder(held, parent) ? { parent, placed: false } : undefined
  }

  /** where the shell sits for this claim; an agent is named only when this shell's observer hello binds it, which tells the shell its name */
  private shellPlace(held: EndpointRow, scope: ClaimScope, now: number, harnessSession?: string | null): ShellPlace {
    const unknown = { kind: "unknown" } as const
    try {
      if (this.defaults().verifyLineage === true) return unknown
      const { parent, grant, refused, ignored } = this.placement(scope, now)
      if (grant || refused || ignored) return unknown
      if (this.placeLineage(scope.self, undefined, harnessSession) !== (parent?.id ?? null)) return unknown
      if (!parent) return held.parent_ep === null ? unknown : { kind: "none" }
      if (parent.id === held.parent_ep || !this.localRow(parent)) return unknown
      if (parent.id === held.id) return { kind: "self" }
      const above = this.ancestorsOf(parent)
      const root = above.at(-1)
      if (root && this.byId(root)?.parent_ep !== null) return unknown
      return { kind: above.includes(held.id) ? "inside" : "under", address: this.address(parent) }
    } catch {
      return unknown
    }
  }

  /** why an exact claim of `handle`, which `held` holds, is refused */
  protected exactRefusal(held: EndpointRow, handle: string, harness: string, now: number, place?: () => ShellPlace): RelayError {
    if ((held.session !== null || held.process !== null) && presenceOf(held, now) !== "offline") {
      return new RelayError(
        "unauthorized",
        `${this.user}/${handle} is held by a live session; a detached job can't act as it. Give the job its own name, e.g. SCP_UNDER=${handle} ${CLI_NAME} send --as ${handle}-wake ...`,
      )
    }
    if (!harnessFits(held.harness, harness)) return new RelayError("unauthorized", `${handle} is a ${held.harness} endpoint: pass --harness ${held.harness}`)
    const error = new RelayError("unauthorized", placementRefusal(handle, { kind: "unknown" }))
    if (place && this.hasTransaction) this.deferred.set(error, { placement: () => new RelayError("unauthorized", placementRefusal(handle, place())) })
    return error
  }

  /**
   * the claim's place: under the nearest lineage endpoint, or under a valid grant's endpoint at or below it; a grant spent by the lineage
   * endpoint or one above it is one its process passed down, and places nothing. An expired, revoked or spent grant refuses only a claim with
   * no lineage; lineage places any other, and the grant is ignored
   */
  private placement(scope: ClaimScope, now: number, exclude?: EndpointRow, hooks?: EndpointRow): Placement {
    if (scope.subagent) return { parent: this.byId(scope.subagent.root) ?? null, grant: null, refused: null }
    const lineage = this.lineageParent(scope.lineage, exclude ?? hooks, scope.hooks)
    if (scope.grant === null) return { parent: lineage, grant: null, refused: null }
    const grant = one<GrantRow>(this.sql, `SELECT * FROM grants WHERE token_hash = ?`, scope.grant)
    const spender = this.spentGrant(scope)?.used_by
    if (spender && lineage && (lineage.id === spender || this.ancestorsOf(lineage).includes(spender))) return { parent: lineage, grant: null, refused: null }
    const issuer = grant ? this.byId(grant.issuer) : undefined
    const under = grant ? this.byId(grant.under) : undefined
    const live = (row: EndpointRow | undefined) => row !== undefined && !row.handle.startsWith(GONE_PREFIX)
    const stale = (reason: string): Placement =>
      lineage ? { parent: lineage, grant: null, refused: null, ignored: reason } : { parent: null, grant: null, refused: reason }
    if (!grant || grant.expires_at <= now || grant.revoked_at !== null || !live(issuer) || !live(under) || under!.kind !== "agent")
      return stale("grant invalid")
    if (grant.used_by !== null) return stale("grant used")
    if (grant.name !== null && grant.name !== (exclude?.handle ?? scope.handle)) return { parent: lineage, grant: null, refused: "grant for another name" }
    if (exclude && (under!.id === exclude.id || this.ancestorsOf(under!).includes(exclude.id)))
      return { parent: lineage, grant: null, refused: "grant under the claimed endpoint" }
    if (lineage && under!.id !== lineage.id && !this.ancestorsOf(under!).includes(lineage.id))
      return { parent: lineage, grant: null, refused: "grant above lineage" }
    return { parent: under!, grant, refused: null }
  }

  /** the first of {@link lineageRows}; full keys only */
  private lineageParent(lineage: string[], ...exclude: (EndpointRow | undefined)[]): EndpointRow | null {
    return this.lineageRows(lineage, ...exclude)[0] ?? null
  }

  /** the agent endpoints holding the first lineage key any of them holds: a row its session still holds first, then shallowest, then oldest */
  private lineageRows(lineage: string[], ...exclude: (EndpointRow | undefined)[]): EndpointRow[] {
    const out = exclude.flatMap((row) => (row ? [row.id] : []))
    if (this.defaults().verifyLineage === true) return []
    for (const key of lineage) {
      if (!PROCESS_KEY.test(key)) continue
      const rows = this.sql
        .all<EndpointRow>(
          `SELECT * FROM endpoints WHERE kind = 'agent' AND process = ? AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'
           ORDER BY connections > 0 OR (session IS NOT NULL AND substr(session, 1, 4) != 'sub:') DESC, COALESCE(depth, 0), created_at, id`,
          key,
        )
        .filter((row) => !out.length || (!out.includes(row.id) && !this.ancestorsOf(row).some((id) => out.includes(id))))
      if (rows.length) return rows
    }
    return []
  }

  /**
   * whether a claim placed under `parent` restarts `row`: it lands where `row` sits (under `row`'s parent, or a root with no placement), or on
   * `row` itself from `row`'s own process; never under `row` or elsewhere in its tree
   */
  /** a local row held only by connections whose harness process exited, as a shim that outlived its harness leaves it */
  private outlived(row: EndpointRow): boolean {
    const pid = Number(/^pid:(\d+):/.exec(row.process ?? "")?.[1])
    return row.connections > 0 && pid > 0 && this.localRow(row) && !this.alive(pid)
  }

  /**
   * whether a claim that walked to `row`, a released row, by its `n`th handle may take it over: one at the claim's own handle that was given
   * rather than derived, the claim's own harness session's or its origin's, one its own harness process holds, one whose grant the claim
   * redeems, or one of no other harness session that {@link keeps} nothing. A handle collision alone never passes a session's endpoint to another
   */
  private proven(
    row: EndpointRow,
    n: number,
    scope: ClaimScope,
    claimant: { harness: string; cwd: string | null; process: string | null; harness_session?: string | null; harness_origin?: string | null },
    hooks?: EndpointRow,
  ): boolean {
    if (n === 1 && scope.derived !== true) return true
    if (row.harness_session !== null && [claimant.harness_session, claimant.harness_origin].includes(row.harness_session)) return true
    if (claimant.process !== null && row.process !== null && sameHarness(row.process, claimant.process)) return true
    if (this.redeems(row, scope, claimant, hooks)) return true
    return !foreign(row, claimant) && !this.keeps(row, claimant)
  }

  /**
   * what no claim without proof takes from `row`: a harness process still running its session, and, from a claim that reports a harness
   * session `row` never did, its children, a worker it runs on another machine and its unread mail. A claim with no harness session cannot
   * show a restart of its own session any other way, so it keeps those
   */
  private keeps(row: EndpointRow, claimant: { harness_session?: string | null }): boolean {
    if (row.process !== null && row.hook_ended === null && this.running(row.process)) return true
    if (!claimant.harness_session) return false
    if (
      one(
        this.sql,
        `SELECT 1 AS y WHERE EXISTS (SELECT 1 FROM endpoints WHERE parent_ep = ? AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}')
         OR EXISTS (SELECT 1 FROM spawn_via WHERE spawner = ? AND ended_at IS NULL)`,
        row.id,
        row.id,
      )
    )
      return true
    return !!one(this.sql, `SELECT 1 AS y FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ? LIMIT 1`, row.id, this.now())
  }

  /**
   * whether a claim placed under `parent` takes `row` back: restarted where it sits, redeemed with its grant, or the same harness session
   * resumed in a process nothing places, as a harness daemon runs its background sessions, which keeps its place
   */
  private returns(
    row: EndpointRow,
    parent: EndpointRow | null,
    scope: ClaimScope,
    claimant: { harness: string; cwd: string | null; process: string | null; harness_session?: string | null },
    hooks?: EndpointRow,
  ): boolean {
    if (this.restarts(row, parent, claimant.process) || this.redeems(row, scope, claimant, hooks)) return true
    return parent === null && scope.grant === null && !!claimant.harness_session && row.harness_session === claimant.harness_session
  }

  private restarts(row: EndpointRow, parent: EndpointRow | null, process: string | null): boolean {
    if (parent?.id === row.id) return process !== null && row.process !== null && sameHarness(row.process, process)
    return (parent?.id ?? null) === row.parent_ep || (parent === null && row.linked !== null)
  }

  /**
   * the local row hibernated by {@link SPAWN_PROVIDER}, or revivable, whose outstanding wake ticket hashes to `ticket`, connectionless and of a
   * fitting harness: the session its waker run resumed taking it back. An unknown or spent ticket is unauthorized
   */
  private ticketed(ticket: string, harness: string): EndpointRow {
    const row = one<EndpointRow>(
      this.sql,
      `SELECT * FROM endpoints WHERE kind = 'agent' AND (wake_ticket = ? OR EXISTS (SELECT 1 FROM json_each(wake_tickets) WHERE value = ?)) AND (hibernate = ? OR (hibernate IS NOT NULL AND revive IS NOT NULL))`,
      ticket,
      ticket,
      SPAWN_PROVIDER,
    )
    if (!row || !this.localRow(row) || !harnessFits(row.harness, harness)) throw new RelayError("unauthorized", "the wake ticket is unknown or spent")
    if (row.connections > 0) throw new RelayError("unavailable", "the endpoint is still held: try again once it lets go")
    return row
  }

  /** the local agent, not hibernated, whose broker wake's waker run in flight got `ticket`: that run binds to it as the agent itself; else null */
  wakeTicketHolder(ticket: unknown): string | null {
    if (typeof ticket !== "string" || !WAKE_TICKET.test(ticket)) return null
    const row = one<EndpointRow>(this.sql, `SELECT * FROM endpoints WHERE kind = 'agent' AND wake_ticket = ?`, this.hash(ticket))
    return row && row.hibernate === null && this.localRow(row) ? row.id : null
  }

  /**
   * whether the claim re-claims `row` with the grant `row` spent: from `row`'s own process or one of its ancestors, or with no lineage from
   * `row`'s harness and the cwd its claims connect from
   */
  private redeems(
    row: EndpointRow,
    scope: ClaimScope,
    claimant: { harness: string; cwd: string | null; process: string | null },
    hooks?: EndpointRow,
  ): boolean {
    const spent = this.spentGrant(scope)
    if (spent?.used_by !== row.id) return false
    const lineage = this.lineageParent(scope.lineage, hooks, scope.hooks)
    if (!lineage) return harnessFits(row.harness, claimant.harness) && spent.spent_cwd !== null && spent.spent_cwd === claimant.cwd
    return this.restarts(row, lineage, claimant.process) || this.ancestorsOf(row).includes(lineage.id)
  }

  /** the claim's grant, when an endpoint spent it */
  private spentGrant(scope: ClaimScope): GrantRow | undefined {
    if (scope.grant === null) return undefined
    return one<GrantRow>(this.sql, `SELECT * FROM grants WHERE token_hash = ? AND used_by IS NOT NULL AND revoked_at IS NULL`, scope.grant)
  }

  /** a claim whose grant is refused fails; its audit row is written after the rollback */
  private grantRefused(scope: ClaimScope, reason: string): RelayError {
    const error = new RelayError("unauthorized", `grant refused: ${reason}`)
    this.deferred.set(error, { endpoint: null, detail: { target: scope.handle, reason }, once: true })
    return error
  }

  private placementChanged(...endpoints: string[]): void {
    this.scopeMemo?.ancestors.clear()
    this.scopeMemo?.limited.clear()
    this.objIdentityChanged(endpoints)
  }

  /** a new row's tree, caps (besides the human's a reset kept), own rules and groups */
  private place(row: EndpointRow, scope: ClaimScope, now: number): void {
    const placement = this.placement(scope, now, row)
    if (placement.refused) throw this.grantRefused(scope, placement.refused)
    if (placement.ignored) this.audit("scope_grant_ignored", row.id, null, { target: this.address(row), reason: placement.ignored })
    const parent = placement.parent
    const depth = parent ? (parent.depth ?? 0) + 1 : 0
    if (depth > LIMITS.depthMax)
      throw new RelayError("scope_refused", `${scope.handle} would sit deeper than ${LIMITS.depthMax} under ${this.address(parent!)}`)
    const caps: ScopeCaps = { caps: [], allow: {} }
    const grant = placement.grant
    if (grant) {
      this.spend(grant, row.id, scope.cwd)
      caps.caps.push(...this.grantCaps(grant))
      const labels = { ...json<Record<string, string>>(grant.labels, {}), ...json<Record<string, string>>(row.labels, {}) }
      this.sql.all(
        `UPDATE endpoints SET labels = ?, title = CASE WHEN title IS NULL OR title IS title_auto THEN COALESCE(?, title) ELSE title END,
         title_auto = CASE WHEN ? IS NOT NULL AND (title IS NULL OR title IS title_auto) THEN NULL ELSE title_auto END WHERE id = ?`,
        JSON.stringify(labels),
        grant.title,
        grant.title,
        row.id,
      )
    }
    const rules = this.boundRules(scope.rules)
    const childDefault = this.defaults().childDefault
    if (parent && !caps.caps.length && childDefault !== "open" && childDefault !== "inherit") {
      for (const dir of this.presetDirs()) caps.caps.push({ id: capId(), dir, by: "policy", sels: PRESET_LISTS[childDefault].map((sel) => ({ sel })) })
    }
    caps.caps.push(...this.capsOf(row).caps)
    this.sql.all(
      `UPDATE endpoints SET tree = ?, parent_ep = ?, parent_addr = NULL, depth = ?, rules = ?, caps = ? WHERE id = ?`,
      parent ? (parent.tree ?? parent.id) : null,
      parent?.id ?? null,
      depth,
      Object.keys(rules).length ? JSON.stringify(rules) : null,
      caps.caps.length ? JSON.stringify(caps) : null,
      row.id,
    )
    const placed = this.byId(row.id)!
    if (row.depth !== placed.depth || row.parent_ep !== placed.parent_ep || row.parent_addr !== placed.parent_addr || row.tree !== placed.tree)
      this.placementChanged(row.id)
    for (const dir of ["in", "out"] as const) this.needGroups(placed, scope.rules[dir])
    if (grant) this.joinGrant(grant, row.id, now)
    if (grant?.peek === "local" && one(this.sql, `UPDATE endpoints SET peek = 'local' WHERE id = ? AND peek IS NULL RETURNING id`, row.id)) {
      this.audit("peek_set", row.id, null, { by: this.addressOf(grant.issuer), auth: "grant", target: this.address(row), before: null, after: "local" })
    }
    if (grant?.prompt && this.byId(row.id)!.peek !== null)
      this.sql.all(`INSERT INTO peek_turns (endpoint, at, role, text) VALUES (?, ?, 'user', ?)`, row.id, now, grant.prompt)
    for (const name of scope.groups) {
      const group = this.groupByName(name)
      if (group && !group.policy && (group.owner === row.id || this.descendantOf(row.id, group.owner))) this.join(name, row.id, row.id, now)
    }
    if (grant) this.objMapGrant(grant, row.id)
    if (parent)
      this.audit("scope_place", row.id, null, {
        by: grant ? this.addressOf(grant.issuer) : this.address(row),
        target: this.address(row),
        parent: this.address(parent),
        ...(grant ? { grant: true } : {}),
      })
  }

  /**
   * a claim that took over or joined an existing endpoint spends a grant that would have placed it, adds its caps to the endpoint's and joins
   * its groups; it moves nothing, unless it joined by session key the endpoint only its session's hooks held, still {@link unplaced}, which
   * the grant places as a new endpoint. The endpoint that spent the grant re-claims with it; any other refused grant fails the claim
   */
  private redeem(row: EndpointRow, scope: ClaimScope, now: number, bySession: boolean): void {
    if (this.spentGrant(scope)?.used_by === row.id) return
    const { grant, refused, ignored } = this.placement(scope, now, row)
    if (refused) throw this.grantRefused(scope, refused)
    if (ignored) this.audit("scope_grant_ignored", row.id, null, { target: this.address(row), reason: ignored })
    if (!grant) return
    if (bySession && this.unplaced(row)) {
      this.place(row, scope, now)
      return
    }
    this.spend(grant, row.id, scope.cwd)
    this.objMapGrant(grant, row.id)
    const caps = this.capsOf(row)
    const base = (cap: ScopeCap) =>
      JSON.stringify([
        cap.dir,
        cap.by,
        cap.sels
          .filter((entry) => entry.via === undefined)
          .map((entry) => JSON.stringify([entry.sel, entry.group ?? null]))
          .sort(),
      ])
    for (const cap of this.grantCaps(grant)) if (!caps.caps.some((had) => base(had) === base(cap))) caps.caps.push(cap)
    this.saveCaps(row.id, caps)
    if (grant.title) this.sql.all(`UPDATE endpoints SET title = COALESCE(title, ?) WHERE id = ?`, grant.title, row.id)
    this.joinGrant(grant, row.id, now)
  }

  /** a local root never named, linked or redeeming a grant, with no parent and no local children, not a subagent's */
  private unplaced(row: EndpointRow): boolean {
    return (
      row.kind === "agent" &&
      this.localRow(row) &&
      row.parent_ep === null &&
      row.parent_addr === null &&
      row.linked === null &&
      row.named === null &&
      !row.session?.startsWith("sub:") &&
      !one(this.sql, `SELECT 1 AS x FROM endpoints WHERE parent_ep = ? LIMIT 1`, row.id) &&
      !one(this.sql, `SELECT 1 AS x FROM grants WHERE used_by = ? LIMIT 1`, row.id)
    )
  }

  private grantCaps(grant: GrantRow): ScopeCap[] {
    return json<{ dir: ScopeDirection; sels: ScopeEntry[] }[]>(grant.caps, []).map((cap) => ({ id: capId(), dir: cap.dir, by: grant.issuer, sels: cap.sels }))
  }

  /** the grant's groups, each while it is still the group the grant was issued for, with the issuer's membership allowance when it could widen */
  private joinGrant(grant: GrantRow, endpoint: string, now: number): void {
    for (const entry of json<GrantGroup[]>(grant.groups, [])) {
      const group = typeof entry === "object" && entry !== null ? this.groupByName(entry.name) : undefined
      if (!group || group.policy || this.groupId(group) !== entry.id) continue
      this.join(group.name, endpoint, grant.issuer, now)
      const issuer = this.byId(grant.issuer)
      const target = this.byId(endpoint)!
      if (entry.allow && issuer && !issuer.handle.startsWith(GONE_PREFIX) && this.authority(issuer, target)) {
        const sel = [`group:${group.name}`]
        const by = this.address(issuer)
        this.allowInto(issuer, target, { in: sel, out: sel }, { by, auth: "grant", via: by, target: this.address(target), group: group.name }, group.name)
      }
    }
  }

  private spend(grant: GrantRow, endpoint: string, cwd: string | null): void {
    this.sql.all(`UPDATE grants SET used_by = ?, spent_cwd = ?, prompt = NULL WHERE token_hash = ? AND used_by IS NULL`, endpoint, cwd, grant.token_hash)
  }

  /** An exact claim still has to prove the current handle through the usual lineage or claim checks. */
  exactAlias(handle: string): Pick<EndpointRow, "id" | "handle"> | undefined {
    if (!validHandle(handle)) return
    const row = this.localHandle(handle, true)
    if (row && row.handle !== handle) return { id: row.id, handle: row.handle }
  }

  /**
   * the endpoint a plain shell's lineage lands on, or null; with `handle`, the one holding it among the endpoints on that lineage key; with
   * `harnessSession` (threads of one shared harness instance), the one of that session, else the first that reported none; else the first
   */
  placeLineage(lineage: unknown, handle?: string, harnessSession?: unknown): string | null {
    const rows = this.lineageRows(lineageKeys(lineage))
    if (handle !== undefined) return rows.find((row) => row.handle === handle)?.id ?? null
    if (typeof harnessSession !== "string") return rows[0]?.id ?? null
    return (rows.find((row) => row.harness_session === harnessSession) ?? rows.find((row) => row.harness_session === null))?.id ?? null
  }

  /** whether a shell carrying the spawn-env grant `token` may act as `endpoint`: the endpoint that spent the grant, or one below it */
  grantBinds(token: unknown, endpoint: string | null): boolean {
    if (typeof token !== "string" || !GRANT_TOKEN.test(token)) throw new RelayError("invalid_params", "grant is a krt_ token")
    const spender = one<GrantRow>(
      this.sql,
      `SELECT * FROM grants WHERE token_hash = ? AND used_by IS NOT NULL AND revoked_at IS NULL`,
      this.hash(token),
    )?.used_by
    return endpoint !== null && !!spender && (endpoint === spender || this.descendantOf(endpoint, spender))
  }

  /** the user's own inbox, claimed by the CLI; `tty` is whether the client said a terminal is attached */
  claimHuman(tty: boolean): EndpointView {
    const human = this.byHandle(HUMAN_HANDLE)!
    this.sql.all(`UPDATE endpoints SET connections = connections + 1, last_seen = ? WHERE id = ?`, this.now(), human.id)
    this.audit("claim", human.id, null, { handle: "", harness: "human", tty })
    return this.view(this.byId(human.id)!)
  }

  /** Keep a pending send's or wait's endpoint ids current until the caller unregisters them. */
  trackMailEndpoints(ids: string[]): () => void {
    this.pendingMail.add(ids)
    return () => this.pendingMail.delete(ids)
  }

  /** The broker binds sockets only after the operation and its optional repair have committed. */
  sessionOperation<T extends { endpoint: EndpointView }>(
    snapshot: SessionProbe["snapshot"],
    run: (probe: SessionProbe) => T,
    beforeMerge?: BeforeMerge,
  ): T & { merge?: SessionMerge } {
    const probe: SessionProbe = { snapshot }
    let result: T & { merge?: SessionMerge }
    try {
      result = this.scopeTx(() => {
        const value = run(probe)
        const merge = probe.attempt && this.reconcile(value.endpoint.id, probe.attempt, beforeMerge)
        if (!merge && probe.attempt?.direct && probe.attempt.evidence?.skew) throw retryLiteralClaim
        return merge ? { ...value, endpoint: this.whoami(merge.survivor), merge } : value
      })
    } catch (error) {
      if (error !== retryLiteralClaim) throw error
      return this.scopeTx(() => run({ snapshot, literalOnly: true }))
    }
    if (result.merge) {
      const { retired, survivor } = result.merge
      for (const ids of this.pendingMail) {
        for (const [i, id] of ids.entries()) if (id === retired) ids[i] = survivor
      }
      for (const [key, title] of this.subagentTitles) {
        if (!key.startsWith(`${retired} `)) continue
        this.subagentTitles.delete(key)
        this.subagentTitles.set(survivor + key.slice(retired.length), title)
      }
    }
    return result
  }

  private clearOtherBindings(column: "session" | "session_key", key: string, harness: string | null, id: string, hook?: string): void {
    const others = `harness = ? AND id != ? ${this.hasRemote ? "AND remote IS NULL" : ""}`
    this.sql.all(`UPDATE endpoints SET ${RESET_REPORTS}, ${column} = NULL WHERE ${column} = ? AND ${others} AND id IS NOT ?`, key, harness, id, hook ?? null)
  }

  private sessionHolders(key: string): string[] {
    return this.sql
      .all<{ id: string }>(
        `SELECT id FROM endpoints WHERE session = ? AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' AND substr(handle, 1, 5) != 'gone:'`,
        key,
      )
      .map((row) => row.id)
  }

  checkProcessHint(process: unknown, hint: unknown): void {
    if (hint !== undefined && !validProcessHint(process, hint, this.processPlatform))
      throw new RelayError("invalid_params", "process_key must be a canonical start for the full process on this host")
  }

  private processRows(pid: number, column: "process" | "session" = "process"): EndpointRow[] {
    return this.sql
      .all<EndpointRow>(
        `SELECT * FROM endpoints WHERE ${column} >= ? AND ${column} < ? ${this.hasRemote ? "AND remote IS NULL" : ""}`,
        `pid:${pid}:`,
        `pid:${pid};`,
      )
      .filter(localAgent)
  }

  private processHolders(pid: number, process: string, observed?: ProcessObservation): string[] {
    return this.processRows(pid, "session")
      .filter((row) => row.session === process || plausible(row.session, observed))
      .map((row) => row.id)
  }

  /** A read plan only. Reauthenticate and select again inside the transaction. */
  processPlan(
    caller: unknown,
    { token, endpoint, hint }: { token?: string; endpoint?: string; hint?: unknown } = {},
  ): { pid: number; merge: boolean; checkAge: boolean; stored?: string } | undefined {
    const row =
      token !== undefined
        ? one<EndpointRow>(this.sql, "SELECT * FROM endpoints WHERE token_hash = ?", this.hash(token))
        : endpoint
          ? this.byId(endpoint)
          : undefined
    if ((token !== undefined || endpoint) && (!row || !sessionAgent(row))) return
    if (typeof caller === "string") caller = stripControl(caller).trim()
    const process = row?.process ?? (typeof caller === "string" ? caller : null)
    const pid = processPid(process)
    if (!pid || !process) return
    const rows = this.processRows(pid).filter((other) => candidate(other) && processPid(other.process) === pid)
    const exact = rows.filter((other) => other.process === process)
    if (exact.length >= 2) return
    const stored = exact[0]?.process_key
    const checked = caller === process && (!hint || hint === stored) && this.checkedStarts.get(process) === stored
    if (rows.length === 1 && stored && (caller === undefined || checked)) return
    const tools = new Set(rows.filter(toolHolder).map((other) => other.harness_session))
    return {
      pid,
      checkAge: row ? caller !== process && needsAgeCheck(row) : !exact.length && rows.some(needsAgeCheck),
      merge: rows.some((other) => !toolHolder(other) && !!other.harness_session && tools.has(other.harness_session)),
      ...(stored && caller === process ? { stored } : {}),
    }
  }

  /** A blocked literal hook can stay split for many calls. Only re-read its start if repair could proceed. */
  hookMayRepair(observed: ProcessObservation, key: string, live: Map<string, SessionPresence>): boolean {
    const rows = this.instanceRows(observed.pid, live).filter((row) => plausible(row.process, observed))
    const hook = rows.find((row) => row.session === key)
    if (!hook) return true
    const pair = skewPair(rows, live, observed, this.processHolders(observed.pid, key, observed), hook.id)
    return !!pair && !!this.sessionPlan(pair)?.compatible
  }

  /** Fingerprint potential discovery pairs before waiting for a host read. */
  discoveryPlan(): Map<number, string> {
    const groups = new Map<number, { rows: EndpointRow[]; holders: [string, string][] }>()
    const group = (pid: number) => {
      let found = groups.get(pid)
      if (!found) {
        found = { rows: [], holders: [] }
        groups.set(pid, found)
      }
      return found
    }
    for (const row of this.sql.all<EndpointRow>(
      "SELECT * FROM endpoints WHERE kind = 'agent' AND ((process IS NOT NULL AND harness = 'claude-code') OR session LIKE 'pid:%') ORDER BY id",
    )) {
      if (!localAgent(row)) continue
      const pid = processPid(row.process)
      if (pid && candidate(row)) group(pid).rows.push(row)
      const holder = processPid(row.session)
      if (holder) group(holder).holders.push([row.id, row.session!])
    }
    const plan = new Map<number, string>()
    for (const [pid, { rows, holders }] of groups) {
      const hook = rows.find(discoveryHook)
      if (!hook || (!rows.some((r) => r.process !== hook.process) && !holders.some(([id]) => id !== hook.id))) continue
      const identity = rows.map((r) => [r.id, r.process, r.process_key, r.session, r.session_key, r.harness_session, r.surface, r.created_at])
      const bindings = rows.some((r) => !r.harness_session) && rows.map((r) => [r.connections, r.wakers, r.wake, r.hook_seen])
      plan.set(pid, JSON.stringify([identity, holders, bindings]))
    }
    return plan
  }

  private instanceRows(pid: number, live: Map<string, SessionPresence>): EndpointRow[] {
    const rows = this.processRows(pid).filter((row) => processPid(row.process) === pid)
    for (const row of rows) {
      row.connections = live.get(row.id)?.connections ?? 0
      row.wakers = live.get(row.id)?.wakers ?? 0
    }
    return rows.filter(candidate)
  }

  private cohort(process: string, live: Map<string, SessionPresence>): EndpointRow[] {
    const rows = this.sql.all<EndpointRow>(`SELECT * FROM endpoints WHERE process = ? AND harness = 'claude-code' AND kind = 'agent'`, process)
    for (const row of rows) {
      const presence = live.get(row.id)
      row.connections = presence?.connections ?? 0
      row.wakers = presence?.wakers ?? 0
    }
    return rows
  }

  private beginSession(
    probe: SessionProbe,
    mode: SessionAttempt["mode"],
    process: string | null,
    session: string | null,
    harnessSession: string | null,
    hint: string | null = null,
    caller: string = process ?? "",
  ): SessionAttempt | undefined {
    if (!process || !PROCESS_KEY.test(process) || session?.startsWith("sub:")) return
    const live = probe.snapshot()
    const before = this.cohort(process, live)
    const exact = before.filter(candidate).length
    if (exact > 2) return
    const attempt: SessionAttempt = { mode, process, session, harnessSession, before, holders: session ? this.sessionHolders(session) : [], live }
    const pid = processPid(process)
    if (pid && exact < 2 && this.observeProcess) {
      const sample = this.observeProcess(pid, "match") ?? undefined
      const rows = this.instanceRows(pid, live).filter(
        (row) =>
          row.process === process ||
          plausible(row.process, sample) ||
          sameInstance(caller, hint, row.process!, row.process_key, undefined, false, this.processPlatform),
      )
      const skew = !!sample && rows.length > 1 && rows.some((row) => row.process !== process)
      const singleton = rows.length === 1 ? rows[0] : undefined
      const checkAge = singleton && singleton.process !== caller && needsAgeCheck(singleton)
      const observed = skew || checkAge ? (this.observeProcess(pid, "confirm") ?? undefined) : sample
      attempt.evidence = { pid, caller, hint, observed, rows, holders: this.processHolders(pid, process, sample), skew }
      if (skew) attempt.before = rows
    }
    probe.attempt = attempt
    return attempt
  }

  private resolveInstance(attempt: SessionAttempt, owner?: string): EndpointRow | undefined {
    const evidence = attempt.evidence
    if (!evidence || (attempt.session && attempt.session !== evidence.caller)) return
    const { rows, holders, observed, caller, hint } = evidence
    if (evidence.skew) {
      if (attempt.mode === "claim" && !attempt.session) return
      const hook = attempt.mode === "hook" ? (owner ?? rows.find((row) => !toolHolder(row))?.id) : undefined
      const pair = skewPair(rows, attempt.live, observed, holders, hook, attempt)
      if (pair) return attempt.mode === "hook" ? pair.hook : pair.tool
      return
    }
    const row = rows[0]
    if (rows.length !== 1 || !row?.process || !derivedKeys(row) || holders.some((id) => id !== row.id)) return
    if (observed && row.process_key && row.process_key !== observed.key && caller !== row.process) return
    const known = rowSessions(row, attempt.live)
    const supplied = attempt.harnessSession || evidence.eventSession
    if (new Set([...known, attempt.harnessSession, evidence.eventSession].filter(Boolean)).size > 1) return
    if (needsAgeCheck(row) && (!observed || !oldEnough(row, observed))) return
    if (sameInstance(caller, hint, row.process, row.process_key, observed, !!supplied && known.has(supplied), this.processPlatform)) return row
  }

  private acceptedKey(row: EndpointRow, attempt: SessionAttempt | undefined, process: string | null, newOrLiteral: boolean): string | null {
    const current = row.process === process ? row.process_key : null
    const evidence = attempt?.evidence
    if (!attempt || !evidence || !process || !localAgent(row)) return current
    const { caller, observed, hint, eventSession } = evidence
    if (evidence.skew && (!current || caller !== process || current === observed?.key)) return current
    if (row.process && row.process !== caller && this.resolveInstance(attempt)?.id !== row.id) return current
    const known = rowSessions(row, attempt.live)
    if (new Set([...known, attempt.harnessSession, eventSession].filter(Boolean)).size > 1) return current
    const supplied = attempt.harnessSession || eventSession
    const near = !!supplied && known.has(supplied)
    if (observed && (newOrLiteral || oldEnough(row, observed)) && canonical(caller, hint, observed, near) && canonical(process, null, observed, near)) {
      if (this.checkedStarts.size >= 4096) this.checkedStarts.clear()
      this.checkedStarts.set(process, observed.key)
      return observed.key
    }
    if (
      row.process_key &&
      row.process &&
      sameInstance(caller, hint, row.process, row.process_key, observed, near, this.processPlatform) &&
      (process === row.process || process === caller)
    )
      return row.process_key
    return current
  }

  private sessionPairBefore(attempt: SessionAttempt): SessionPair | undefined {
    const pair = sessionPair(attempt.before, attempt.live, undefined, attempt)
    if (pair && attempt.session && this.sessionPlan(pair)?.compatible) return pair
    return
  }

  private reconcile(id: string, attempt: SessionAttempt, beforeMerge?: BeforeMerge): SessionMerge | undefined {
    const { mode, live, direct } = attempt
    const skew = attempt.evidence?.skew ? attempt.evidence : undefined
    if (skew && mode === "claim" && !attempt.session) return
    const rows = skew ? this.instanceRows(skew.pid, live).filter((row) => plausible(row.process, skew.observed)) : this.cohort(attempt.process, live)
    const current = rows.find((row) => row.id === id)
    if (!current || !sessionAgent(current)) return
    const incoming = mode !== "hook"
    const token = current.token_hash
    const surface = current.surface
    if (direct) {
      if (id !== direct.hook.id || !token || current.connections) return
      current.token_hash = null
    } else if (incoming) current.connections++
    const pair = sessionPair(rows, live, incoming ? undefined : id, attempt)
    if (!pair) return
    const { tool, hook, key } = pair
    if (skew && this.processHolders(skew.pid, attempt.process, skew.observed).some((other) => other !== hook.id && other !== tool.id)) return
    if (incoming && (direct ? direct.tool.id !== tool.id || direct.key !== key : id !== tool.id)) return
    if (this.sessionHolders(key).some((other) => other !== hook.id && other !== tool.id)) return
    const graph = this.sessionPlan(pair)
    if (!graph?.compatible) {
      // Only a live binding routes the next hook to its own endpoint.
      if (!skew && id === tool.id && tool.session === key && !hook.session && !attempt.before.some((row) => row.id === id && row.session === key)) {
        this.sql.all(`UPDATE endpoints SET session = CASE WHEN id = ? THEN ? END WHERE id IN (?, ?)`, hook.id, key, tool.id, hook.id)
      }
      return
    }
    if (beforeMerge) this.pass(() => beforeMerge((viewer) => this.visibleRow(this.mustEndpoint(viewer), tool)))
    const from = this.address(tool)
    const to = this.address(hook)
    if (graph.detach)
      this.sql.all(
        `UPDATE endpoints SET parent_ep = ?, parent_addr = ?, linked = ?, link_under = ? WHERE id = ?`,
        tool.parent_ep,
        tool.parent_addr,
        tool.linked,
        tool.link_under,
        hook.id,
      )
    this.sql.all(`UPDATE endpoints SET parent_ep = ? WHERE parent_ep = ?`, hook.id, tool.id)
    for (const [child, depth] of graph.depths) this.sql.all(`UPDATE endpoints SET tree = ?, depth = ? WHERE id = ?`, depth ? graph.root : null, depth, child)
    this.sql.all(`UPDATE groups SET tree = ? WHERE tree = ?`, graph.root, tool.id)
    this.sql.all(`UPDATE OR IGNORE admins SET subject = ? WHERE subject = ?`, hook.id, tool.id)
    this.sql.all(`DELETE FROM admins WHERE subject = ?`, tool.id)
    this.sql.all(`UPDATE topics SET owner = ? WHERE owner = ?`, hook.id, tool.id)
    for (const [table, columns] of [
      ["topic_members", "publish, added_by, at"],
      ["topic_subs", "cursor, muted, at"],
    ]) {
      this.sql.all(
        `INSERT OR IGNORE INTO ${table} (topic, endpoint, ${columns}) SELECT topic, ?, ${columns} FROM ${table} WHERE endpoint = ?`,
        hook.id,
        tool.id,
      )
      this.sql.all(`DELETE FROM ${table} WHERE endpoint = ?`, tool.id)
    }
    this.mergeMail(tool.id, hook.id)
    this.mergeBlocks(tool.id, hook.id, graph.movePause)
    this.sql.all(`UPDATE aliases SET endpoint = ? WHERE endpoint = ?`, hook.id, tool.id)
    this.sql.all(`INSERT INTO aliases (handle, endpoint, created_at) VALUES (?, ?, ?)`, tool.handle, hook.id, this.now())
    this.objectives.transferSession(() => this.transferIdentity(hook, tool))
    this.sql.all(
      `UPDATE endpoints SET parent_ep = NULL, parent_addr = NULL, link_under = NULL, linked = NULL, tree = NULL, depth = 0,
       process = NULL, surface = NULL, hook_seen = NULL, wake = NULL, waker_left = NULL, peek = NULL, connections = 0, wakers = 0 WHERE id = ?`,
      tool.id,
    )
    const stale = staleReports(hook)
    if (stale) this.sql.all(`UPDATE endpoints SET ${RESET_REPORTS} WHERE id = ?`, hook.id)
    const compatible = !staleReports(tool) && (stale || !hook.report_session || !tool.report_session || hook.report_session === tool.report_session)
    this.sql.all(
      `UPDATE endpoints SET tool_reported = MAX(tool_reported, ?), hook_reported = MAX(hook_reported, ?), report_key = ?, report_session = ?,
       token_hash = ?, surface = ?, session = ?, session_key = ?, process_key = ?, wake = ?, waker_left = ?, connections = ?, wakers = ?,
       rules = COALESCE(rules, ?), title = COALESCE(title, ?), title_auto = CASE WHEN title IS NULL THEN ? ELSE title_auto END, peek = COALESCE(peek, ?),
       status_note = CASE WHEN status_state IS NULL THEN ? ELSE status_note END, status_state = COALESCE(status_state, ?) WHERE id = ?`,
      compatible ? tool.tool_reported : 0,
      compatible ? tool.hook_reported : 0,
      reportKey(hook.process, key),
      reportThread(stale ? undefined : hook, compatible ? tool : undefined),
      mode === "claim" ? token : tool.token_hash,
      mode === "claim" ? surface : tool.surface,
      key,
      key,
      skew?.observed?.key ?? hook.process_key ?? tool.process_key,
      tool.wake,
      tool.waker_left,
      tool.connections + (direct ? 1 : 0),
      tool.wakers,
      tool.rules,
      tool.title,
      tool.title_auto,
      tool.peek,
      tool.status_note,
      tool.status_state,
      hook.id,
    )
    if (this.objHome() === "local") {
      for (const event of this.objectives.principalContinued(tool.id, hook.id)) this.objOut.events.push(event)
      this.objIdentityChanged([...new Set([tool.id, hook.id, ...graph.depths.keys()])])
    }
    this.audit("merge", hook.id, null, { from, to, reason: "session" })
    const was = attempt.before.find((row) => row.id === hook.id)?.handle
    return {
      retired: tool.id,
      retiredEpoch: tool.report_epoch,
      from,
      survivor: hook.id,
      session: key,
      ...(was && was !== hook.handle ? { survivorWas: was } : {}),
    }
  }

  private sessionObjectiveBound({ tool, hook }: SessionPair): boolean {
    if (this.holdsObjective(tool)) return true
    for (const row of [tool, hook]) {
      if (row.obj_spend != null) return true
      if (!row.obj_provider) continue
      // A pending operation has no holder. A confirmed binding outlives its item.
      if (row.objective != null) return true
      let binding: { op_id?: string; holder?: string } | null
      try {
        binding = JSON.parse(row.obj_provider)
      } catch {
        continue
      }
      if (typeof binding?.op_id === "string" && binding.op_id && !binding.holder) return true
    }
    const ids = [tool.id, hook.id]
    if (this.objAskPending?.(tool.id, hook.id) || this.objExternal?.busy?.(tool.id, hook.id)) return true
    const now = this.now()
    if (one(this.sql, `SELECT 1 FROM obj_asks WHERE target = ? AND expires_at >= ? LIMIT 1`, tool.id, now)) return true
    if (
      one(
        this.sql,
        `SELECT 1 FROM (
           SELECT worker AS id FROM obj_bridge_grants
           UNION ALL SELECT issuer FROM grants WHERE (obj_bridge IS NOT NULL OR obj_provider IS NOT NULL)
             AND used_by IS NULL AND revoked_at IS NULL AND expires_at > ?
           UNION ALL SELECT json_extract(CASE WHEN json_valid(spend) THEN spend END, '$.granter') FROM obj_bridge_grants WHERE spend IS NOT NULL
         ) WHERE id IN (?, ?) LIMIT 1`,
        now,
        ...ids,
      )
    )
      return true
    // The host creates these tables independently, on first use.
    const tables = new Set(
      this.sql
        .all<{ name: string }>(
          "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('obj_host_sends', 'obj_host_idem', 'obj_host_state', 'obj_host_jobs', 'judge_holds')",
        )
        .map((r) => r.name),
    )
    if (
      tables.has("obj_host_sends") &&
      one(this.sql, `SELECT 1 FROM obj_host_sends WHERE caller IN (?, ?) AND json_extract(${HOST_SEND_JSON}, '$.expires') > ? LIMIT 1`, ...ids, now)
    )
      return true
    if (
      tables.has("obj_host_idem") &&
      one(
        this.sql,
        `SELECT 1 FROM obj_host_idem WHERE caller IN (?, ?, ?, ?) AND at >= ? LIMIT 1`,
        ...ids,
        `gen:${tool.id}`,
        `gen:${hook.id}`,
        now - LIMITS.idempotencyS * 1000,
      )
    )
      return true
    if (tables.has("judge_holds")) {
      const side = tables.has("obj_host_state")
      if (
        one(
          this.sql,
          `WITH holds(origin, side) AS (
             SELECT CASE WHEN json_valid(h.origin) THEN h.origin END, ${side ? "CASE WHEN json_valid(s.value) THEN s.value END" : "NULL"}
             FROM judge_holds h ${side ? "LEFT JOIN obj_host_state s ON s.key = 'hold:' || h.id" : ""}
             WHERE h.state IN ('held', 'releasing')
           ), asks(comment, target) AS (
             SELECT json_extract(origin, '$.obj.comment'), json_extract(origin, '$.obj.to') FROM holds WHERE json_type(origin, '$.obj.comment') = 'text'
             UNION ALL
             SELECT json_extract(side, '$.comment'), json_extract(side, '$.to') FROM holds WHERE json_type(side, '$.comment') = 'text'
           )
           SELECT 1 FROM asks WHERE comment <> '' AND target IN (?, ?)
           ${this.objExternal ? "" : "AND EXISTS (SELECT 1 FROM obj_comments WHERE id = asks.comment AND kind = 'ask')"} LIMIT 1`,
          ...ids,
        )
      )
        return true
    }
    if (!this.objExternal) return false
    // A finish can outlive its local copy, and a spend can outlive the worker's binding.
    return (
      tables.has("obj_host_jobs") &&
      !!one(
        this.sql,
        `WITH pair(tool, hook) AS (VALUES (?, ?)),
         jobs AS (SELECT kind, CASE WHEN json_valid(payload) THEN payload END AS payload FROM obj_host_jobs)
         SELECT 1 FROM pair, jobs WHERE (
           (kind IN ('obj_idem_store', 'provider_idem_store') AND json_extract(payload, '$.caller') IN (tool, hook))
           OR (kind IN ('obj_grant_map', 'provider_grant_map', 'grant_recheck') AND json_extract(payload, '$.endpoint') IN (tool, hook))
           OR (kind = 'obj_grant_map' AND json_extract(payload, '$.granter') IN (tool, hook))
           OR (kind = 'provider_grant_map' AND json_extract(payload, '$.mapping') IS NULL AND json_extract(payload, '$.spend.granter') IN (tool, hook))
           OR (kind = 'obj_release' AND tool IN (json_extract(payload, '$.agent'), json_extract(payload, '$.to')))
           OR (kind = 'obj_ask_sent' AND json_extract(payload, '$.to') = tool)
           OR (kind = 'obj_answered' AND json_extract(payload, '$.from') = tool)
         ) LIMIT 1`,
        ...ids,
      )
    )
  }

  private sessionTree(pair?: SessionPair) {
    const below = pair
      ? `WITH RECURSIVE branch(id) AS (SELECT id FROM endpoints WHERE id IN (?, ?) UNION SELECT e.id FROM endpoints e JOIN branch b ON e.parent_ep = b.id)`
      : ""
    const args = pair ? [pair.tool.id, pair.hook.id] : []
    const children = new Map<string, string[]>()
    for (const { id, parent_ep } of this.sql.all<{ id: string; parent_ep: string }>(
      `${below} SELECT id, parent_ep FROM endpoints WHERE parent_ep IS NOT NULL ${pair ? "AND parent_ep IN (SELECT id FROM branch)" : ""}`,
      ...args,
    )) {
      const ids = children.get(parent_ep) ?? []
      ids.push(id)
      children.set(parent_ep, ids)
    }
    const parents = new Map<string, Set<string>>()
    for (const { used_by, under } of this.sql.all<{ used_by: string; under: string }>(
      `${below} SELECT used_by, under FROM grants WHERE used_by IS NOT NULL ${pair ? "AND used_by IN (SELECT id FROM branch)" : ""}`,
      ...args,
    )) {
      const required = parents.get(used_by) ?? new Set()
      required.add(under)
      parents.set(used_by, required)
    }
    const aliases = pair ? undefined : new Set(this.sql.all<{ handle: string }>("SELECT handle FROM aliases").map((row) => row.handle))
    // Dropping one pending mirror rename can break a chain of handles on reconnect.
    const renaming = new Set<string>()
    if (one(this.sql, `SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'obj_host_state'`)) {
      for (const { id } of this.sql.all<{ id: string }>(
        `SELECT h.key AS id FROM obj_host_state s, json_each(CASE WHEN json_valid(s.value) THEN s.value END, '$.handles') h
         WHERE s.key GLOB 'renames:grant_maps:*'`,
      ))
        renaming.add(id)
    }
    const objective = pair && this.sessionObjectiveBound(pair)
    // A launch reserves its handle before the launcher can claim it.
    const chatLaunch =
      !!pair &&
      !!one(this.sql, "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'broker_chat_launches'") &&
      !!one(
        this.sql,
        "SELECT 1 FROM broker_chat_launches WHERE state = 'active' AND (endpoint_id IN (?, ?) OR endpoint IN (?, ?)) LIMIT 1",
        ...args,
        pair.tool.handle,
        pair.hook.handle,
      )
    const paused =
      !!pair &&
      !!one(
        this.sql,
        "SELECT 1 FROM blocks WHERE pair IN (?, ?) AND until > ? LIMIT 1",
        `tree:${pair.tool.tree ?? pair.tool.id}`,
        `tree:${pair.hook.tree ?? pair.hook.id}`,
        this.now(),
      )
    return { children, parents, aliases, renaming, objective, chatLaunch, paused }
  }

  private sessionSettingsMatch(tool: EndpointRow, hook: EndpointRow, detach: boolean, rootHandle: string): boolean {
    if (tool.rules !== null && hook.rules !== null && tool.rules !== hook.rules && normalizedRules(tool.rules) !== normalizedRules(hook.rules)) return false
    const a = this.nodeOf(tool)
    const b = this.nodeOf(hook)
    const local = [a, b].flatMap(sessionRuleSelectors)
    const siblings = tool.parent_ep !== null && tool.parent_ep === hook.parent_ep
    if (!detach && !siblings && (this.policyHasTreeRelations || local.some(treeRelation))) return false
    const from = a.subject
    const to = b.subject
    if (from.scope?.rootHandle !== rootHandle && (this.policyHasNamedFleet || local.some(namedFleet))) return false
    // The survivor may gain judge coverage but must keep the tool's coverage.
    return (
      this.policySelectors.every((sel) => matches(sel, from, undefined, this.policyBound) === matches(sel, to, undefined, this.policyBound)) &&
      this.judgeSelectors.every((sel) => !matches(sel, from, undefined, this.policyBound) || matches(sel, to, undefined, this.policyBound))
    )
  }

  /** Conflicting settings prevent a merge but leave a proven split visible to discovery. */
  private sessionPlan(pair: SessionPair, tree = this.sessionTree(pair)) {
    const { tool, hook } = pair
    const visited = new Set([hook.id])
    let detach = false
    let root = hook
    let depth = 0
    let parent = hook.parent_ep
    while (parent) {
      if (visited.has(parent)) return
      visited.add(parent)
      const row = this.byId(parent)
      if (!row) return
      if (row.id === tool.id) {
        detach = true
        root = hook
        depth = 0
      } else {
        root = row
        depth++
      }
      parent = row.parent_ep
    }
    if (depth > LIMITS.depthMax) return
    const place = detach ? tool : hook
    if (tree.aliases ? tree.aliases.has(tool.handle) : this.aliasTarget(tool.handle)) return
    const fits = (id: string, parent: string | null) => {
      for (const under of tree.parents.get(id) ?? []) if ((under === tool.id ? hook.id : under) !== parent) return false
      return true
    }
    if (!fits(tool.id, place.parent_ep) || !fits(hook.id, place.parent_ep)) return
    const different = tool.caps !== hook.caps
    let capsCompatible = !different || preservesCaps(this.capsOf(tool), this.capsOf(hook))
    if (different && tree.parents.has(tool.id) && this.capsOf(tool).caps.length) capsCompatible = false
    if (this.defaults().childDefault === "inherit") {
      if (tool.parent_ep !== place.parent_ep && this.inheritedCaps(tool, this.capsOf(tool)).length) capsCompatible = false
      if (detach && this.inheritedCaps(hook, this.capsOf(hook)).length) capsCompatible = false
      if (different && tree.children.get(tool.id)?.some((id) => id !== hook.id) && this.limited(tool, 0)) capsCompatible = false
    }
    const depths = new Map([[hook.id, depth]])
    for (const [parent, depth] of depths) {
      const children = tree.children.get(parent) ?? []
      const moved = parent === hook.id ? (tree.children.get(tool.id) ?? []) : []
      for (const id of [...children, ...moved]) {
        if (id === tool.id || (detach && id === hook.id)) continue
        if (depths.has(id) || depth >= LIMITS.depthMax || !fits(id, parent)) return
        depths.set(id, depth + 1)
      }
    }
    const priorRoot = tool.tree ?? tool.id
    const sameTree = priorRoot === (hook.tree ?? hook.id)
    const movePause = tree.paused && sameTree && priorRoot === tool.id && detach && root.id === hook.id
    const compatible =
      capsCompatible &&
      (!tree.paused || movePause || (sameTree && root.id === priorRoot)) &&
      !tree.objective &&
      !tree.chatLaunch &&
      !tree.renaming.has(tool.id) &&
      this.sessionSettingsMatch(tool, hook, detach, root.handle)
    return { detach, depths, root: root.id, compatible, movePause }
  }

  private mergeBlocks(from: string, to: string, movePause: boolean): void {
    for (const { pair } of this.sql.all<{ pair: string }>("SELECT pair FROM blocks WHERE instr(pair, ?) > 0", from)) {
      const [a, b] = pair.split("|")
      let next: string | undefined
      if (movePause && pair === `tree:${from}`) next = `tree:${to}`
      else if (a && b && (a === from || b === from)) {
        const other = a === from ? b : a
        if (other !== to && other !== from) next = pairKey(to, other)
      } else continue
      if (next)
        this.sql.all(
          `INSERT INTO blocks (pair, until) SELECT ?, until FROM blocks WHERE pair = ?
           ON CONFLICT (pair) DO UPDATE SET until = MAX(blocks.until, excluded.until)`,
          next,
          pair,
        )
      this.sql.all("DELETE FROM blocks WHERE pair = ?", pair)
    }
  }

  private mergeMail(from: string, to: string): void {
    type Copy = {
      message_id: string
      seq: number
      acked_at: number | null
      injected_at: number | null
      deferred_at: number | null
      deferred_ack: number | null
    }
    const copies = this.sql.all<Copy>(
      `SELECT message_id, seq, acked_at, injected_at, deferred_at, deferred_ack FROM deliveries
       WHERE endpoint IN (?, ?) AND message_id IN (
         SELECT message_id FROM deliveries WHERE endpoint IN (?, ?) GROUP BY message_id HAVING COUNT(*) > 1 AND SUM(endpoint = ?) > 0
       ) ORDER BY message_id, (offered_hold IS NOT NULL AND COALESCE(offered_until, 0) > ?) DESC, endpoint = ? DESC, seq`,
      from,
      to,
      from,
      to,
      from,
      this.now(),
      to,
    )
    for (let i = 0; i < copies.length; ) {
      const keep = copies[i++]!
      let ack = keep.acked_at !== null ? keep : undefined
      let injected = keep.injected_at
      while (copies[i]?.message_id === keep.message_id) {
        const other = copies[i++]!
        if (other.acked_at !== null && (!ack || (ack.deferred_ack && !other.deferred_ack))) ack = other
        injected ??= other.injected_at
        this.sql.all(`DELETE FROM deliveries WHERE seq = ?`, other.seq)
      }
      if (ack || injected !== null)
        this.sql.all(
          `UPDATE deliveries SET acked_at = ?, injected_at = ?, deferred_at = ?, deferred_ack = ?, offered_hold = NULL, offered_until = NULL WHERE seq = ?`,
          ack?.acked_at ?? null,
          injected,
          ack?.deferred_at ?? null,
          ack?.deferred_ack ?? null,
          keep.seq,
        )
    }
    this.sql.all(`UPDATE deliveries SET endpoint = ? WHERE endpoint = ?`, to, from)
    this.sql.all(`UPDATE messages SET from_ep = ? WHERE from_ep = ?`, to, from)
    if (one(this.sql, `SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'judge_holds'`))
      this.sql.all(`UPDATE judge_holds SET from_ep = ? WHERE from_ep = ?`, to, from)
    const judged = one(this.sql, `SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'judge_sent'`)
    for (const table of judged ? ["idempotency", "judge_sent"] : ["idempotency"]) {
      this.sql.all(`UPDATE OR IGNORE ${table} SET from_ep = ? WHERE from_ep = ?`, to, from)
      this.sql.all(`DELETE FROM ${table} WHERE from_ep = ?`, from)
    }
  }

  resume(
    token: string,
    hints: { session?: unknown; process?: unknown; process_key?: unknown; harness_session?: unknown; cwd?: unknown } = {},
    probe?: SessionProbe,
  ): EndpointView {
    return this.tx(() => {
      const row = typeof token === "string" ? one<EndpointRow>(this.sql, `SELECT * FROM endpoints WHERE token_hash = ?`, this.hash(token)) : undefined
      if (!row || row.handle.startsWith(GONE_PREFIX) || row.handle.startsWith("gone:")) throw new RelayError("unauthorized", "unknown resume token")
      this.checkProcessHint(hints.process, hints.process_key)
      if (localAgent(row)) {
        const session = cleanText(hints.session, "session", 128)
        const process = cleanText(hints.process, "process", 128)
        const harnessSession = cleanText(hints.harness_session, "harness_session", 128)
        const cwd = cleanText(hints.cwd, "cwd", 1024)
        if (process !== null && !ANY_PROCESS_KEY.test(process)) throw new RelayError("invalid_params", "process is a key pid:<pid>[:<start time>]")
        if (harnessSession !== null && !HARNESS_SESSION.test(harnessSession))
          throw new RelayError("invalid_params", "harness_session is a harness's session id: letters, digits, . _ : -")
        const leaked = [session, harnessSession, cwd].map((v) => (v ? findSecret(v) : null)).find(Boolean)
        if (leaked) throw new RelayError("secret_refused", `the claim looks like it carries a credential (${leaked})`)
        if (!subSession(row) && !session?.startsWith("sub:")) {
          const attempt =
            probe && row.harness === "claude-code"
              ? this.beginSession(
                  probe,
                  "resume",
                  row.process,
                  session,
                  harnessSession,
                  typeof hints.process_key === "string" ? hints.process_key : null,
                  process ?? row.process ?? "",
                )
              : undefined
          const different = !!process && !!row.process && process !== row.process
          if (different && (!attempt || this.resolveInstance(attempt)?.id !== row.id)) {
            if (probe) delete probe.attempt
          } else {
            if (different && probe && row.process) probe.admitted = { id: row.id, process: row.process }
            const key = (different && session === process ? row.process : session) ?? row.session_key
            const occupied = key === row.process && attempt?.evidence?.holders.some((id) => id !== row.id)
            const restore = row.session === null && key && !occupied && !this.sessionHolders(key).some((id) => id !== row.id)
            const current = row.session ?? row.session_key
            const thread = !row.connections && (restore || key === current) ? harnessSession : null
            this.bindReports(row, row.process, restore ? key : current, thread, !!restore && current !== key)
            if (restore) {
              const hook = hookForTransfer(probe?.attempt, row.id, key)
              this.clearOtherBindings("session_key", key, row.harness, row.id, hook?.id)
              this.sql.all(`UPDATE endpoints SET session = ?, session_key = ? WHERE id = ?`, key, key, row.id)
            }
            const accepted = this.acceptedKey(row, attempt, row.process, process === row.process)
            if (accepted && accepted !== row.process_key && (process || !row.process_key))
              this.sql.all("UPDATE endpoints SET process_key = ? WHERE id = ?", accepted, row.id)
          }
        }
      }
      this.sql.all(`UPDATE endpoints SET connections = connections + 1, last_seen = ? WHERE id = ?`, this.now(), row.id)
      this.audit("resume", row.id, null, {})
      return this.view(this.byId(row.id)!)
    })
  }

  /**
   * A connection let go; the last one ends the session key unless the session's hooks still report. With `settle` (a lasting connection, such
   * as a shim's), an endpoint left offline drops a working or waiting status, which no one is left to keep current; true when it did.
   */
  disconnect(endpoint: string, options: { settle?: boolean } = {}): boolean {
    const now = this.now()
    this.sql.all(
      `UPDATE endpoints SET connections = MAX(connections - 1, 0), last_seen = ?,
       session = CASE WHEN connections <= 1 AND (hook_seen IS NULL OR hook_seen < ?) THEN NULL ELSE session END WHERE id = ?`,
      now,
      now - LIMITS.hookIdleS * 1000,
      endpoint,
    )
    const row = this.mustEndpoint(endpoint)
    if (!options.settle || this.presence(row, now) !== "offline" || (row.status_state !== "working" && row.status_state !== "waiting")) return false
    this.sql.all(`UPDATE endpoints SET status_state = NULL, status_note = NULL WHERE id = ?`, endpoint)
    return true
  }

  /** refreshes last_seen, unless it is less than `everyMs` old */
  touch(endpoint: string, everyMs = 0): void {
    const now = this.now()
    this.sql.all(`UPDATE endpoints SET last_seen = ? WHERE id = ? AND COALESCE(last_seen, 0) <= ?`, now, endpoint, now - everyMs)
  }

  /** every connection let go, as when the broker starts after a crash; an agent's session stays present for ${LIMITS.restartGraceS} s, while its shim reconnects */
  resetConnections(): void {
    this.sql.all(
      `UPDATE endpoints SET connections = 0, hook_seen = CASE WHEN kind = 'agent' AND hook_ended IS NULL THEN MAX(COALESCE(hook_seen, 0), ?) ELSE hook_seen END WHERE connections > 0`,
      this.now() - (LIMITS.hookIdleS - LIMITS.restartGraceS) * 1000,
    )
    this.sql.all(`UPDATE endpoints SET wakers = 0, waker_left = ? WHERE wakers > 0`, this.now())
  }

  whoami(endpoint: string): EndpointView {
    return this.view(this.mustEndpoint(endpoint))
  }

  /**
   * with `viewer` (an agent's id), only the endpoints it may message, and itself; a parent it cannot see is null. The human's id as `viewer` is
   * the human without a terminal, which sees only what it may message with no exemption. `peekable` marks what each viewer may peek; without a
   * viewer, `peekable: true` marks rows as the human at a terminal sees them
   */
  list(
    filters: {
      all?: boolean | undefined
      /** historic agents too, which only `all` lists otherwise */
      historic?: boolean | undefined
      harness?: string | undefined
      kind?: EndpointKind | undefined
      presence?: Presence | undefined
      viewer?: string | undefined
      peekable?: boolean | undefined
    } = {},
    live?: Map<string, SessionPresence>,
    diagnostics = true,
    pending?: Map<string, number>,
  ): EndpointView[] {
    return this.listPass((now) => [...this.listNow(filters, now, { live, diagnostics, pending })])
  }

  searchList(
    query: unknown,
    filters: NonNullable<Parameters<RelayCore["list"]>[0]>,
    legacy: boolean,
    live?: Map<string, SessionPresence>,
    pending?: Map<string, number>,
  ): AgentSearchResult {
    const tokens = validateAgentQuery(query)
    return this.listPass((now) => {
      const search = { legacy }
      const rows = this.listNow(filters, now, { live, search, pending })
      const wider = filters.all === true ? undefined : this.listNow({ ...filters, all: true }, now, { search })
      return searchAgents(rows, tokens, wider)
    })
  }

  sendCandidates(from: string, address: string, unverified: boolean, legacy: boolean): AgentCandidate[] {
    const segment = agentTargetSegment(address, this.addressUsers())
    if (segment === null) return []
    return this.listPass((now) => {
      const rows = this.listNow({ kind: "agent", viewer: from }, now, { search: { legacy, sender: { unverified } } })
      return agentCandidates(rows, segment)
    })
  }

  private listPass<T>(read: (now: number) => T): T {
    const now = this.now()
    this.endExited(now)
    this.settleOffline(now)
    return this.pass(() => read(now))
  }

  private *listNow(
    filters: NonNullable<Parameters<RelayCore["list"]>[0]>,
    now: number,
    options: {
      live?: Map<string, SessionPresence> | undefined
      diagnostics?: boolean
      pending?: Map<string, number> | undefined
      search?: { legacy: boolean; sender?: { unverified: boolean } }
    },
  ): IterableIterator<EndpointView> {
    const { live, diagnostics = true, pending, search } = options
    const cutoff = now - LIMITS.listOfflineWithinS * 1000
    const viewer = filters.viewer === undefined ? undefined : this.mustEndpoint(filters.viewer)
    const shown = viewer ? this.visibility(viewer) : undefined
    const peeker = viewer ?? (filters.peekable === true ? this.byHandle(HUMAN_HANDLE)! : undefined)
    const unverified = viewer?.kind === "human" && (search?.sender?.unverified ?? true)
    const splits = new Set<string>()
    const notes = diagnostics && live ? this.wakeNotes(live, viewer, unverified, splits) : undefined
    const rows = filters.all ? this.listed() : filters.historic === true ? this.recent(cutoff) : (this.active(now) ?? this.recent(cutoff))
    for (const row of rows) {
      if (!filters.all) {
        const recent = row.connections > 0 || row.kind === "human" || (row.last_seen ?? 0) >= cutoff
        if (!recent && !waking(row, now) && !this.rootWake(row, now) && !this.hibernated(row)) continue
        if (filters.historic !== true && this.historic(row, now)) continue
      }
      if (filters.harness && row.harness !== filters.harness) continue
      if (filters.kind && row.kind !== filters.kind) continue
      if (search?.sender && row.id === viewer?.id) continue
      if (viewer && row.id !== viewer.id && !this.mayMessage(viewer, row, unverified)) continue
      const view = this.view(row, shown, search ? now : undefined)
      if (filters.presence && view.presence !== filters.presence) continue
      if (search?.legacy) view.address = legacyAddresses(view.address) as string
      if (missingHook(row) && (view.presence === "online" || view.presence === "idle")) {
        const binding = live?.get(row.id)
        if (!binding?.draining && !binding?.sessions.some((id) => row.report_session && row.report_session !== id)) view.hook_note = "no_hook_reported"
      }
      const note = notes?.get(row.id)
      if (view.wake === null || note?.wake === null) Object.assign(view, note)
      if (diagnostics && live) {
        const delivery = this.deliveryNote(row, now, viewer?.id, splits.has(row.id), pending)
        if (delivery) view.delivery_note = delivery
      }
      if (peeker && this.peekableBy(peeker, row, unverified)) view.peekable = row.peek!
      yield view
    }
  }

  /** Recheck a terminal's candidates after the batch of host observations. */
  confirmUnattended(listed: EndpointView[], pending: Map<string, number>, observations: Map<number, ProcessObservation>, legacy = false): void {
    const now = this.now()
    for (const view of listed) {
      const pid = pending.get(view.id)
      const observed = pid && observations.get(pid)
      if (!observed) continue
      const row = this.byId(view.id)
      if (!row || (legacy ? legacyAddresses(this.address(row)) : this.address(row)) !== view.address) continue
      const note = this.deliveryNote(row, now, undefined, false, undefined, observed)
      if (note === "unattended") view.delivery_note = note
    }
  }

  private deliveryNote(
    row: EndpointRow,
    now: number,
    viewer: string | undefined,
    split: boolean,
    pending?: Map<string, number>,
    sample?: ProcessObservation,
  ): EndpointView["delivery_note"] {
    if (!localAgent(row) || row.connections || row.wake_ticket || row.wake_tickets || row.hold_ref) return
    if (hasPush(row, this.wakeDeclined(row, viewer)) || (row.status_state === "done" && this.rootWake(row, now)?.root.wakers)) return
    const cutoff = now - 3_600_000
    if (viewer === undefined && !row.hibernate && row.process && Math.max(row.created_at, row.reset_at ?? 0, row.hook_owned ?? this.started) < cutoff) {
      const pid = processPid(row.process)
      if (pid && one(this.sql, "SELECT 1 FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ? LIMIT 1", row.id, now)) {
        const observed = sample ?? this.observeProcess?.(pid, "match")
        if (!observed) pending?.set(row.id, pid)
        if (observed && canonical(row.process, row.process_key, observed)) return "unattended"
      }
    }
    if (row.hook_seen === null || row.status_state === "done" || presenceOf(row, now) === "offline" || activeHookTurn(row, now)) return
    for (const wait of this.mailWaits?.(row.id) ?? []) {
      if (wait.kind === "inbox" || wait.kind === "reply") return
      if (this.holds(row, wait, true) && (wait.kind !== "stop" || this.stopShows(row, now))) return
    }
    return split ? "possible_split" : "no_push"
  }

  private wakeNotes(live: Map<string, SessionPresence>, viewer: EndpointRow | undefined, unverified: boolean, splits?: Set<string>) {
    const notes = new Map<string, Pick<EndpointView, "wake_note" | "wake_on" | "wake">>()
    const byProcess = new Map<string, EndpointRow[]>()
    const holders = new Map<string, string[]>()
    const byPid = new Map<number, EndpointRow[]>()
    const heldByPid = new Map<number, EndpointRow[]>()
    const remembered = new Map<number, EndpointRow[]>()
    const tools = new Set<string>()
    const hooks: EndpointRow[] = []
    for (const row of this.listed()) {
      const retained = splits && localAgent(row) && row.session_key !== row.session && processPid(row.session_key)
      if (retained) {
        const group = remembered.get(retained) ?? []
        group.push(row)
        remembered.set(retained, group)
      }
      if (row.session) {
        const ids = holders.get(row.session) ?? []
        ids.push(row.id)
        holders.set(row.session, ids)
        const pid = processPid(row.session)
        if (pid && localAgent(row)) {
          const group = heldByPid.get(pid) ?? []
          group.push(row)
          heldByPid.set(pid, group)
        }
      }
      if (!candidate(row)) continue
      const pid = processPid(row.process)
      if (pid) {
        const group = byPid.get(pid) ?? []
        group.push(row)
        byPid.set(pid, group)
      }
      if (row.process && PROCESS_KEY.test(row.process)) {
        const rows = byProcess.get(row.process) ?? []
        rows.push(row)
        byProcess.set(row.process, rows)
      }
      if (toolHolder(row)) {
        if (row.session) tools.add(row.session)
        if (row.session_key) tools.add(row.session_key)
      }
      if (discoveryHook(row)) hooks.push(row)
    }
    let tree: ReturnType<RelayCore["sessionTree"]> | undefined
    for (const hook of hooks) {
      const key = hook.session ?? hook.session_key
      if (!key) continue
      const rows = byProcess.get(hook.process ?? "") ?? []
      let pair: SessionPair | undefined
      if (rows.length <= 1) {
        const noTool = !toolHolder(hook) && !tools.has(key) && !holders.get(key)?.some((id) => id !== hook.id)
        const pid = processPid(hook.process)
        const others = pid ? (byPid.get(pid) ?? []) : []
        const observed = pid ? (this.observeProcess?.(pid, "match") ?? undefined) : undefined
        const possible = others.filter((row) => plausible(row.process, observed))
        const outside = (pid ? (heldByPid.get(pid) ?? []) : []).filter((row) => plausible(row.session, observed)).map((row) => row.id)
        const other = possible.find((row) => row.id !== hook.id)
        if (!other) {
          if (noTool && !outside.some((id) => id !== hook.id)) notes.set(hook.id, { wake_note: "no_tool_surface" })
          continue
        }
        if (
          splits &&
          pid &&
          observed &&
          possible.length === 2 &&
          possible.includes(hook) &&
          possibleSplit(hook, other, live, observed) &&
          outside.every((id) => id === hook.id || id === other.id) &&
          !remembered.get(pid)?.some((r) => r.id !== hook.id && r.id !== other.id && plausible(r.session_key, observed))
        ) {
          tree ??= this.sessionTree()
          const reader = viewer ?? this.byHandle(HUMAN_HANDLE)!
          if (this.sessionPlan({ hook, tool: other, key }, tree) && possible.every((r) => this.mayMessage(reader, r, unverified))) splits.add(hook.id)
        }
        // Without session ids, report each literal binding's own MCP surface.
        if (
          observed &&
          possible.length === 2 &&
          possible.includes(hook) &&
          toolHolder(other) &&
          possible.every((row) => verifiedProcessWithoutSessionId(row, live, observed)) &&
          outside.every((id) => id === hook.id || id === other.id)
        ) {
          if (noTool) notes.set(hook.id, { wake_note: "no_tool_surface" })
          if (mcpWake(hook) && other.connections && other.wakers && mcpWake(other)) notes.set(hook.id, { wake: null })
          continue
        }
        // A separate tool claim can leave the hook with its own token after a veto. Only discovery discounts it.
        if (toolHolder(hook)) {
          const index = possible.findIndex((row) => row.id === hook.id)
          if (index >= 0) possible[index] = { ...hook, token_hash: null, connections: 0 }
        }
        pair = skewPair(possible, live, observed, outside)
      } else if (rows.length === 2) pair = sessionPair(rows, live)
      if (!pair || pair.hook.id !== hook.id || holders.get(key)?.some((id) => id !== hook.id && id !== pair.tool.id)) continue
      const tool = pair.tool
      if (!tool.connections || !tool.wakers || !wakeOf(tool)) continue
      tree ??= this.sessionTree()
      if (!this.sessionPlan(pair, tree)) continue
      const visible = !viewer || viewer.id === tool.id || this.mayMessage(viewer, tool, unverified)
      notes.set(hook.id, { wake_note: "split", ...(visible ? { wake_on: this.address(tool) } : {}) })
    }
    return notes
  }

  /** the addresses `viewer` sees: those it may message or be messaged by, and itself */
  visibleTo(viewer: string): Set<string> {
    return this.pass(() => new Set(this.visibleRows(this.mustEndpoint(viewer)).map((row) => this.address(row))))
  }

  private visibleRows(me: EndpointRow): EndpointRow[] {
    return this.pass(() => this.listed().filter((row) => this.visibleRow(me, row)))
  }

  private visibleRow(me: EndpointRow, row: EndpointRow): boolean {
    return row.id === me.id || (me.kind === "human" ? this.mayMessage(me, row, true) : this.sees(me, row))
  }

  /** the ids `me` sees ({@link visibleRows}), each decided when first asked */
  private visibility(me: EndpointRow): Shown {
    const seen = new Map<string, boolean>()
    return {
      has: (id) => {
        let shown = seen.get(id)
        if (shown === undefined) {
          const row = this.byId(id)
          shown = row !== undefined && row.kind !== "system" && !row.handle.startsWith(GONE_PREFIX) && this.listable(row) && this.visibleRow(me, row)
          seen.set(id, shown)
        }
        return shown
      },
    }
  }

  /**
   * runs `fn` as one read pass: rows by id, policy subjects and scope nodes are derived once for all of it. A write through this core
   * starts them over, so a pass never reads its own stale derivations
   */
  protected pass<T>(fn: () => T): T {
    if (this.passMemo) return fn()
    this.passMemo = newPassMemo()
    try {
      return fn()
    } finally {
      this.passMemo = null
    }
  }

  /** rows the current read pass already read, so its lookups by id take them instead of reading each again */
  protected known(rows: EndpointRow[]): void {
    const memo = this.passMemo
    if (memo) for (const row of rows) memo.rows.set(row.id, row)
  }

  /** the user's own inbox */
  humanId(): string {
    return this.byHandle(HUMAN_HANDLE)!.id
  }

  /** the endpoints `viewer` may message under its scope and the policy, with the rule that admits each; `unverified`: the human without a terminal */
  peers(
    viewer: string,
    options: { unverified?: boolean; all?: boolean | undefined; historic?: boolean | undefined } = {},
    live?: Map<string, SessionPresence>,
  ): PeerView[] {
    return this.pass(() => this.peersNow(viewer, options, live))
  }

  /** without `all` or `historic`, historic agents are left out */
  private peersNow(
    viewer: string,
    options: { unverified?: boolean; all?: boolean | undefined; historic?: boolean | undefined },
    live?: Map<string, SessionPresence>,
  ): PeerView[] {
    const me = this.mustEndpoint(viewer)
    const world = this.scopeWorld(me)
    const unverified = me.kind === "human" && options.unverified === true
    const now = this.now()
    const historic = options.all === true || options.historic === true
    const notes = live && this.wakeNotes(live, me, unverified)
    return ((historic ? null : this.active(now)) ?? this.listed())
      .filter((row) => row.id !== me.id && (historic || !this.historic(row, now)) && this.mayMessage(me, row, unverified))
      .map((row) => {
        const view = this.view(row)
        return {
          address: view.address,
          kind: view.kind,
          presence: view.presence,
          title: view.title,
          status: view.status,
          reason: this.peerReason(world, me, row, unverified),
          ...(view.wake === null ? notes?.get(row.id) : {}),
          ...(this.peekableBy(me, row, unverified) ? { peekable: row.peek! } : {}),
          ...(view.historic ? { historic: true as const } : {}),
        }
      })
  }

  /** what a peer is to the viewer and the selectors that admit it, or the reason a pass needs no list */
  private peerReason(world: ScopeWorld, me: EndpointRow, row: EndpointRow, unverified: boolean): string {
    const decision = this.decide(world, me, row, undefined, unverified)
    if (!decision.admitted) return decision.reasons.join("; ")
    return `${relationText(this.subject(row), this.subject(me))} (${decision.admitted.join(", ") || "open"})`
  }

  /** a status line: without a state the current one stays (working when there is none), without a note the current note (the agent's now) stays */
  status(endpoint: string, state: unknown, note: unknown): void {
    if (state !== undefined && (typeof state !== "string" || !STATUS_STATES.includes(state as StatusState))) {
      throw new RelayError("invalid_params", `state must be one of ${STATUS_STATES.join(", ")}`)
    }
    const text = oneLine(note, "note", LIMITS.noteChars)
    if (text && findSecret(text)) throw this.refuse(endpoint, "secret_refused", "the status note looks like it carries a credential")
    this.sql.all(
      `UPDATE endpoints SET status_state = COALESCE(?, status_state, 'working'), status_note = COALESCE(?, status_note, ''), last_seen = ?,
       tldr_turn = CASE WHEN ? THEN COALESCE(prompts, 0) ELSE tldr_turn END WHERE id = ?`,
      state ?? null,
      text,
      this.now(),
      text === null ? 0 : 1,
      endpoint,
    )
  }

  /** an agent's own title, shown in list and whoami; empty clears it, and no claim overwrites it */
  title(endpoint: string, value: unknown): EndpointView {
    const row = this.mustEndpoint(endpoint)
    if (row.kind !== "agent") throw new RelayError("invalid_params", "only an agent endpoint has a title")
    const title = oneLine(value, "title", 64) || null
    if (title && findSecret(title)) throw this.refuse(endpoint, "secret_refused", "the title looks like it carries a credential")
    this.sql.all(`UPDATE endpoints SET title = ?, title_auto = NULL, title_turn = NULL WHERE id = ?`, title, endpoint)
    this.audit("title", endpoint, null, { title })
    return this.whoami(endpoint)
  }

  /**
   * a hook's guess at the session's title, from the harness's own summary or the first prompt's first line; whether it changed the title.
   * Never over a title set explicitly; the first prompt fills only an empty title, and a summary replaces an inferred one at most every
   * ${LIMITS.titleRefreshTurns} prompts, or at once over the first prompt's
   */
  inferTitle(endpoint: string, params: { text?: unknown; from?: unknown }, options: { transient?: boolean; process?: string } = {}): boolean {
    if (params.from !== "summary" && params.from !== "prompt") throw new RelayError("invalid_params", "from is summary or prompt")
    if (typeof params.text !== "string") throw new RelayError("invalid_params", "text must be a string")
    const row = this.mustEndpoint(endpoint)
    if (row.kind !== "agent" || !this.holds(row, options)) return false
    const title = hookTitle(params.text)
    if (!title || title === row.title) return false
    if (row.title !== null && row.title !== row.title_auto) return false
    const turn = row.prompts ?? 0
    if (params.from === "prompt" && row.title !== null) return false
    if (params.from === "summary" && row.title !== null && row.title_turn !== null && turn - row.title_turn < LIMITS.titleRefreshTurns) return false
    this.sql.all(`UPDATE endpoints SET title = ?, title_auto = ?, title_turn = ? WHERE id = ?`, title, title, params.from === "summary" ? turn : null, endpoint)
    return true
  }

  /**
   * how the session holding an agent endpoint wakes it when idle, one of {@link WAKES}; `none` clears it. Only the process holding the
   * endpoint sets it through a hook. Setting a broker wake again clears its failure or decline; whether it changed
   */
  setWake(endpoint: string, value: unknown, options: { transient?: boolean; process?: string; ref?: unknown } = {}): boolean {
    if (typeof value !== "string" || !WAKES.includes(value as Wake)) throw new RelayError("invalid_params", `via must be one of ${WAKES.join(", ")}`)
    const ref = options.ref === undefined || options.ref === null ? null : this.wakeRef(options.ref)
    if (ref !== null && (value !== "spawn-resume" || options.transient))
      throw new RelayError("invalid_params", "ref goes only with spawn-resume, from the connection that holds the spawn")
    const row = this.mustEndpoint(endpoint)
    if (row.kind !== "agent") throw new RelayError("invalid_params", "only an agent endpoint wakes")
    if (!this.holds(row, options)) return false
    const wake = value === "none" ? null : value
    const hold = options.transient ? row.hold_ref : ref
    const retry = row.wake === wake && brokerWake(row) && (row.wake_note !== null || row.wake_declined !== null)
    if (row.wake === wake && row.hold_ref === hold && !retry) return false
    this.sql.all(`UPDATE endpoints SET wake = ?, hold_ref = ? WHERE id = ?`, wake, hold, endpoint)
    if (!row.hibernate && (row.wake !== wake || retry))
      this.sql.all(
        `UPDATE endpoints SET wake_tried = NULL, wake_fails = 0, wake_note = NULL, wake_declined = NULL, declined_message = NULL, declined_from = NULL WHERE id = ?`,
        endpoint,
      )
    return row.wake !== wake || retry
  }

  /**
   * a connection that set the endpoint's wake starts (`live`) or stops counting as its waker. A hook's (`grace`) still counts for
   * LIMITS.restartGraceS after it closes, while its harness starts the next one
   */
  waker(endpoint: string, live: boolean, options: { grace?: boolean } = {}): void {
    if (live) this.sql.all(`UPDATE endpoints SET wakers = wakers + 1 WHERE id = ?`, endpoint)
    else {
      const now = this.now()
      this.sql.all(
        `UPDATE endpoints SET wakers = MAX(wakers - 1, 0), waker_left = CASE WHEN ? THEN ? ELSE waker_left END WHERE id = ?`,
        options.grace ? 1 : 0,
        now,
        endpoint,
      )
      if (!options.grace) this.lapseWake(endpoint, now)
    }
  }

  /** clears a wake no waker holds once a hook waker's grace ran out too: nothing is left to wake the endpoint */
  private lapseWake(endpoint: string, now: number): void {
    this.sql.all(
      `UPDATE endpoints SET wake = NULL WHERE id = ? AND wakers = 0 AND COALESCE(waker_left, 0) < ? AND NOT ${BROKER_WAKE_SQL}`,
      endpoint,
      now - LIMITS.restartGraceS * 1000,
    )
  }

  /**
   * a title for the caller's in-process subagent `id` from the description its parent gave it; the subagent's endpoint id when it changed one.
   * It fills only a title nobody set, as an inferred one, and waits for the subagent's claim when it has no endpoint yet
   */
  subagentTitle(endpoint: string, params: { id?: unknown; title?: unknown }, options: { transient?: boolean; process?: string } = {}): string | null {
    if (typeof params.id !== "string" || !SUBAGENT_ID.test(params.id)) throw new RelayError("invalid_params", "id is the subagent's id")
    if (typeof params.title !== "string") throw new RelayError("invalid_params", "title must be a string")
    const row = this.mustEndpoint(endpoint)
    const title = hookTitle(params.title)
    if (row.kind !== "agent" || !this.holds(row, options) || !title) return null
    const prefix = `sub:${params.id}:`
    const sub = one<{ id: string }>(
      this.sql,
      `SELECT id FROM endpoints WHERE kind = 'agent' AND parent_ep = ? AND substr(session, 1, ?) = ? ORDER BY COALESCE(last_seen, created_at) DESC LIMIT 1`,
      row.id,
      prefix.length,
      prefix,
    )
    if (sub) return this.fillTitle(sub.id, title) ? sub.id : null
    const key = `${row.id} ${params.id}`
    this.subagentTitles.delete(key)
    this.subagentTitles.set(key, title)
    for (const old of this.subagentTitles.keys()) {
      if (this.subagentTitles.size <= SUBAGENT_TITLES_KEPT) break
      this.subagentTitles.delete(old)
    }
    return null
  }

  /** the title a parent named subagent `id` with before it had an endpoint, given to `endpoint`; whether it changed its title */
  private takeSubagentTitle(root: string, id: string, endpoint: string): boolean {
    const title = this.subagentTitles.get(`${root} ${id}`)
    if (title === undefined) return false
    this.subagentTitles.delete(`${root} ${id}`)
    return this.fillTitle(endpoint, title)
  }

  /** an inferred title for an endpoint whose title nobody set */
  private fillTitle(endpoint: string, title: string): boolean {
    return (
      one(
        this.sql,
        `UPDATE endpoints SET title = ?, title_auto = ?, title_turn = NULL WHERE id = ? AND (title IS NULL OR title = title_auto) AND title IS NOT ? RETURNING id`,
        title,
        title,
        endpoint,
        title,
      ) !== undefined
    )
  }

  /**
   * a session joins on demand: its hook claim registers or takes back its endpoint, marked seen now even right after a leave, and `handle`,
   * when given, renames it in place ({@link rename}'s rules). Nothing is kept when the rename is refused. `handedOff` hears a background
   * hand-off the claim made
   */
  joinSession(
    claim: Claim,
    handle?: unknown,
    under?: unknown,
    handedOff?: (moved: { from: string; retired: string }) => void,
    probe?: SessionProbe,
  ): EndpointView {
    return this.scopeTx(() => {
      const { endpoint, handedOff: moved } = this.claim(claim, { transient: true, ...(probe ? { probe } : {}) })
      if (moved) handedOff?.(moved)
      const row = this.mustEndpoint(endpoint.id)
      if (handle !== undefined && handle !== null && handle !== "") this.renameRow(row, handle, false)
      this.sql.all(`UPDATE endpoints SET hook_seen = ?, hook_ended = NULL WHERE id = ?`, this.now(), row.id)
      this.wakeDone(row.id, "join")
      this.audit("join", row.id, null, { handle: this.byId(row.id)!.handle })
      if (under !== undefined && under !== null && under !== "") {
        const me = this.byId(row.id)!
        const parent = this.resolve(under)
        if (parent.id !== me.parent_ep && !this.mayLinkUnder(me, parent)) throw unreachable(under)
        this.link(me, parent, { by: this.address(me), auth: "session" })
      }
      return this.whoami(row.id)
    })
  }

  /**
   * the human links a local root directly. An agent (session, self or lineage auth) adopts a local root under itself directly when it may
   * message it: not itself, an ancestor or a subagent's endpoint. A child that sits under another parent is asked to consent through the normal
   * send path instead
   */
  adopt(actor: ScopeActor, params: { endpoint: unknown; parent?: unknown }, options?: { tty?: boolean }): AdoptResult
  adopt(actor: ScopeActor, params: { endpoint: unknown; parent?: unknown }, options: { tty?: boolean; send: AdoptSend }): AdoptResult | Promise<AdoptResult>
  adopt(
    actor: ScopeActor,
    params: { endpoint: unknown; parent?: unknown },
    options: { tty?: boolean; send?: AdoptSend } = {},
  ): AdoptResult | Promise<AdoptResult> {
    const prepared: { result: AdoptResult; sender?: { from: string; auth: "session" | "self"; under: string } } = this.scopeTx(() => {
      const me = this.actorRow(actor)
      if (actor.kind === "human") this.needTerminal(actor, me, params.endpoint)
      const target = this.resolve(params.endpoint)
      if (target.kind !== "agent" || !this.localRow(target)) throw new RelayError("invalid_params", "only a local agent endpoint can be linked")
      const parentAddress = params.parent ?? (actor.kind === "human" ? undefined : this.address(me))
      if (parentAddress === undefined || parentAddress === null || parentAddress === "")
        throw new RelayError("invalid_params", "the human names the parent to link under")
      const parent = this.resolve(parentAddress)
      const refused = (message: string) => this.scopeRefused(actor, me, { target: this.address(target), reason: "adopt" }, message)
      if (actor.kind !== "human" && parent.id !== me.id) throw refused("an agent adopts only under itself")
      const result: AdoptResult = { endpoint: this.whoami(target.id), parent: this.address(parent) }
      if (actor.kind === "human" || options.tty === true) {
        this.link(target, parent, this.actorDetail(actor, me))
        return { result: { ...result, endpoint: this.whoami(target.id) } }
      }
      if (target.id === me.id) throw refused("an agent cannot adopt itself")
      if (this.ancestorsOf(me).includes(target.id)) throw refused(`${this.address(target)} sits above you: an agent cannot adopt its own ancestor`)
      if (target.session?.startsWith("sub:")) throw refused(`${this.address(target)} is a subagent's endpoint: it stays under its root`)
      if (target.parent_ep === me.id) return { result }
      if (target.parent_ep !== null || target.parent_addr !== null) {
        if (actor.auth === "lineage") throw refused("only the session itself may ask a child that sits under another parent to link")
        return { result, sender: { from: me.id, auth: actor.auth === "self" ? "self" : "session", under: this.parentAddress(target) } }
      }
      this.checkScope(me, target, String(params.endpoint))
      const policy = policyRefusal(this.policy, this.subject(me), this.subject(target), this.policyBound)
      if (policy) throw new RelayError("policy_refused", `${policy} (${this.address(target)})`)
      this.link(target, me, this.actorDetail(actor, me))
      return { result: { ...result, endpoint: this.whoami(target.id) } }
    })
    if (!prepared.sender) return prepared.result
    const { result } = prepared
    const { from, auth, under } = prepared.sender
    const send: SendParams = {
      to: result.endpoint.address,
      kind: "request",
      ttl_s: 86_400,
      body: `${result.parent} asks you to link under it as its worker. You sit under ${under} now: you can accept only once you are a root again. To accept, run ${CLI_NAME} link accept <id> with this message's id, or ${CLI_NAME} join --under ${result.parent} (relay_link_accept {id} or relay_join {under: "${result.parent}"}).`,
    }
    const requested = (sent: SendResult): AdoptResult => ({ ...result, ...(sent.held ? { held: sent.held } : { requested: sent.id }) })
    return options.send ? options.send(from, send, { link: auth }).then(requested) : requested(this.send(from, send, { link: auth }))
  }

  /** accepts a broker-issued request delivered to the caller's own session */
  linkAccept(actor: ScopeActor, params: { id: unknown }): { endpoint: EndpointView; parent: string } {
    return this.scopeTx(() => {
      if (actor.kind !== "endpoint" || actor.auth === "lineage") throw new RelayError("scope_refused", "only the session itself accepts a link request")
      const me = this.actorRow(actor)
      const request = this.delivered(me.id, params.id)
      if (!request?.link || request.kind !== "request") throw new RelayError("not_found", "no link request delivered to this endpoint")
      const parent = this.mustEndpoint(request.from.endpoint)
      if (parent.kind !== "agent") throw new RelayError("invalid_params", "the requesting parent is no longer an agent")
      this.link(me, parent, { ...this.actorDetail(actor, me), request: request.id })
      return { endpoint: this.whoami(me.id), parent: this.address(parent) }
    })
  }

  /**
   * a linked agent back to a root: its subtree moves along and the policy's child scope comes off. The human at a terminal unlinks any local
   * agent; an agent only itself, and only when the policy's `defaults.unlink` is `self`, since a worker detaching widens its own scope
   */
  unlink(actor: ScopeActor, params: { endpoint?: unknown } = {}): { endpoint: EndpointView; parent: string } {
    return this.scopeTx(() => {
      const me = this.actorRow(actor)
      if (actor.kind === "human") this.needTerminal(actor, me, params.endpoint)
      else if (actor.auth === "lineage") throw new RelayError("scope_refused", "only the session itself unlinks it: run this from the session's own shell")
      const target = params.endpoint === undefined ? me : this.resolve(params.endpoint)
      if (actor.kind !== "human" && target.id !== me.id) throw new RelayError("scope_refused", "an agent unlinks only itself")
      if (target.kind !== "agent" || !this.localRow(target)) throw new RelayError("invalid_params", "only a local agent endpoint can be unlinked")
      if (target.parent_ep === null && target.parent_addr === null)
        throw new RelayError("invalid_params", `${this.address(target)} is a root: it has no parent`)
      if (actor.kind !== "human" && this.policy?.defaults?.unlink !== "self")
        throw this.scopeRefused(
          actor,
          me,
          { target: this.address(target), reason: "unlink" },
          "unlinking widens a worker's scope: only the human at a terminal unlinks it (policy defaults.unlink: self lets it)",
        )
      if (target.parent_ep === null) {
        const from = this.linkedParent(target) ?? target.parent_addr!
        this.sql.all(`UPDATE endpoints SET parent_addr = NULL, linked = NULL, link_under = NULL WHERE id = ?`, target.id)
        this.placementChanged(target.id)
        this.audit("unlink", target.id, null, { ...this.actorDetail(actor, me), target: this.address(target), parent: from })
        this.pruneTopics()
        return { endpoint: this.whoami(target.id), parent: from }
      }
      const parent = this.byId(target.parent_ep)
      const from = parent ? this.address(parent) : target.parent_ep
      const shift = target.depth ?? 0
      this.sql.all(
        `WITH RECURSIVE below(id) AS (SELECT id FROM endpoints WHERE parent_ep = ? UNION SELECT e.id FROM endpoints e JOIN below b ON e.parent_ep = b.id)
         UPDATE endpoints SET tree = ?, depth = depth - ? WHERE id IN (SELECT id FROM below)`,
        target.id,
        target.id,
        shift,
      )
      const caps = this.capsOf(target)
      const kept = caps.caps.filter((cap) => cap.by !== "policy")
      this.sql.all(
        `UPDATE endpoints SET tree = NULL, parent_ep = NULL, depth = 0, linked = NULL, caps = ?, link_under = NULL WHERE id = ?`,
        kept.length || Object.keys(caps.allow).length ? JSON.stringify({ ...caps, caps: kept }) : null,
        target.id,
      )
      this.placementChanged(target.id)
      this.audit("unlink", target.id, null, { ...this.actorDetail(actor, me), target: this.address(target), parent: from })
      this.pruneTopics()
      return { endpoint: this.whoami(target.id), parent: from }
    })
  }

  /**
   * `row`, a root, and its subtree moved under `parent`, a local agent that is neither `row` nor one of its descendants; a parent on another
   * machine goes to {@link linkAcross}
   */
  private link(row: EndpointRow, parent: EndpointRow, by: { by: string; auth: string; request?: string }): void {
    if (!this.localRow(parent)) {
      const key = this.linkAcross(row, parent)
      if (row.parent_addr === key) return
      if (row.parent_ep !== null || row.parent_addr !== null) throw this.alreadyLinked(row)
      this.sql.all(`UPDATE endpoints SET parent_addr = ?, linked = ?, link_under = NULL WHERE id = ?`, key, this.now(), row.id)
      this.placementChanged(row.id)
      this.audit("adopt", row.id, by.request ?? null, { ...by, target: this.address(row), parent: this.address(parent) })
      this.pruneTopics()
      return
    }
    if (parent.kind !== "agent") throw new RelayError("invalid_params", "the parent is an agent endpoint")
    if (row.parent_ep === parent.id) return
    if (parent.id === row.id || this.ancestorsOf(parent).includes(row.id))
      throw new RelayError("scope_refused", `${this.address(parent)} sits under ${this.address(row)}: a session cannot go under its own descendant`)
    if (row.parent_ep !== null || row.parent_addr !== null) throw this.alreadyLinked(row)
    const depth = (parent.depth ?? 0) + 1
    const deepest = one<{ d: number | null }>(this.sql, `SELECT MAX(depth) AS d FROM endpoints WHERE tree = ?`, row.id)?.d ?? 0
    if (deepest + depth > LIMITS.depthMax)
      throw new RelayError("scope_refused", `${this.address(row)} would sit deeper than ${LIMITS.depthMax} under ${this.address(parent)}`)
    const tree = parent.tree ?? parent.id
    this.sql.all(`UPDATE endpoints SET tree = ?, depth = depth + ? WHERE tree = ?`, tree, depth, row.id)
    const caps = this.capsOf(row)
    const childDefault = this.defaults().childDefault
    if (childDefault !== "open" && childDefault !== "inherit" && !caps.caps.some((cap) => cap.by === "policy"))
      for (const dir of this.presetDirs()) caps.caps.push({ id: capId(), dir, by: "policy", sels: PRESET_LISTS[childDefault].map((sel) => ({ sel })) })
    this.sql.all(
      `UPDATE endpoints SET tree = ?, parent_ep = ?, depth = ?, linked = ?, caps = ?, link_under = NULL WHERE id = ?`,
      tree,
      parent.id,
      depth,
      this.now(),
      caps.caps.length || Object.keys(caps.allow).length ? JSON.stringify(caps) : null,
      row.id,
    )
    this.placementChanged(row.id)
    this.audit("adopt", row.id, by.request ?? null, { ...by, target: this.address(row), parent: this.address(parent) })
    this.pruneTopics()
  }

  /** a link of `row`, which already sits under a parent, to another one */
  private alreadyLinked(row: EndpointRow): RelayError {
    return new RelayError("scope_refused", `${this.address(row)} already sits under ${this.parentAddress(row)}; unlink it first`)
  }

  /** the address of the parent `row` sits under, local or on another machine */
  private parentAddress(row: EndpointRow): string {
    const local = row.parent_ep ? this.byId(row.parent_ep) : undefined
    return local ? this.address(local) : row.parent_addr !== null ? (this.linkedParent(row) ?? row.parent_addr) : "another agent"
  }

  /**
   * the key `<machine>/<handle>` that links `row`, a local agent, under `parent`, an agent on another machine, once the parent is checked; no
   * inherited or child-default caps come with it. A relay of one machine has no such parent
   */
  protected linkAcross(_row: EndpointRow, _parent: EndpointRow): string {
    throw new RelayError("invalid_params", "the parent is a local agent endpoint")
  }

  /** whether `a` and `b` are a parent and its child on different machines */
  protected linkedAcross(_a: EndpointRow, _b: EndpointRow): boolean {
    return false
  }

  /** the address of `row`'s parent on another machine, null when it has none; with `shown`, null for a parent outside it */
  protected linkedParent(_row: EndpointRow, _shown?: Shown): string | null {
    return null
  }

  /**
   * renames an agent in place: its id, mail, threads, status, title and relations stay. An agent renames only itself, and only a root unless
   * the policy's `defaults.rename` is `self`; the human at a terminal renames any local agent. The new handle is valid and held by no other endpoint,
   * except an offline one {@link renameRow} takes over
   */
  rename(
    actor: ScopeActor,
    params: { endpoint?: unknown; handle: unknown; take_over?: unknown },
  ): { endpoint: EndpointView; from: string; session: string | null; retired?: string } {
    if (params.take_over !== undefined && typeof params.take_over !== "boolean") throw new RelayError("invalid_params", "take_over is true or false")
    return this.scopeTx(() => {
      const me = this.actorRow(actor)
      if (actor.kind === "human") this.needTerminal(actor, me, params.endpoint)
      else if (actor.auth === "lineage") throw new RelayError("scope_refused", "only the session itself renames it: run this from the session's own shell")
      const target = params.endpoint === undefined ? me : this.resolve(params.endpoint)
      if (actor.kind !== "human" && target.id !== me.id) throw new RelayError("scope_refused", "an agent renames only itself")
      if (target.kind !== "agent" || !this.localRow(target)) throw new RelayError("invalid_params", "only a local agent endpoint can be renamed")
      const retired = this.renameRow(target, params.handle, actor.kind === "human", params.take_over === true)
      return { endpoint: this.whoami(target.id), from: target.handle, session: target.session, ...(retired ? { retired } : {}) }
    })
  }

  /**
   * the human at a terminal puts each auto-named local agent back on the released endpoint named by a rename or a grant of its harness session, else of the session
   * it forks, where that one sits where the agent sits or the agent is an unplaced root: taken over as a hook's rehome takes it, each at
   * most once (a session match first, then a live agent, then the latest seen). An endpoint still held by the harness process of the session
   * the agent forks, idle since the agent's endpoint was created, pairs too, as a background hand-off the claim did not catch: `live`, applied only
   * with `live` (else listed unapplied), its old connections closed. `dry_run` only lists the pairs; a refused one is skipped, audited `relink_refused`
   */
  relink(actor: ScopeActor, params: { dry_run?: unknown; live?: unknown } = {}): { relinked: Relinked[] } {
    if (params.dry_run !== undefined && typeof params.dry_run !== "boolean") throw new RelayError("invalid_params", "dry_run is true or false")
    if (params.live !== undefined && typeof params.live !== "boolean") throw new RelayError("invalid_params", "live is true or false")
    return this.scopeTx(() => {
      const me = this.actorRow(actor)
      if (actor.kind !== "human") throw new RelayError("scope_refused", "only the human at a terminal relinks endpoints")
      this.needTerminal(actor, me, undefined)
      const now = this.now()
      const rows = this.sql
        .all<EndpointRow>(
          `SELECT * FROM endpoints WHERE kind = 'agent' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' AND (session IS NULL OR substr(session, 1, 4) != 'sub:')`,
        )
        .filter((row) => this.localRow(row))
      const granted = new Set(
        this.sql.all<{ id: string }>(`SELECT e.id FROM endpoints e JOIN grants g ON g.used_by = e.id AND g.name = e.handle`).map((r) => r.id),
      )
      const chosen = new Set(rows.filter((row) => row.named !== null || granted.has(row.id)).map((row) => row.id))
      const pairs: { row: EndpointRow; held: EndpointRow; by: "session" | "origin"; live: boolean }[] = []
      for (const row of rows) {
        if (chosen.has(row.id) || (row.harness_session === null && row.harness_origin === null)) continue
        for (const held of rows) {
          if (!chosen.has(held.id) || held.id === row.id || held.harness_session === null) continue
          if (!harnessFits(held.harness, row.harness ?? "cli") && !sameProvider(held.harness, row.harness ?? "cli")) continue
          if (held.parent_ep !== row.parent_ep && !(row.parent_ep === null && row.parent_addr === null)) continue
          const by = held.harness_session === row.harness_session ? "session" : held.harness_session === row.harness_origin ? "origin" : null
          if (!by) continue
          if (this.released(held, now)) pairs.push({ row, held, by, live: false })
          else if (by === "origin" && held.created_at < row.created_at && !revivable(held) && !busySince(held, row.created_at, false, now))
            pairs.push({ row, held, by, live: true })
        }
      }
      const live = (row: EndpointRow) => (presenceOf(row, now) === "offline" ? 1 : 0)
      pairs.sort(
        (a, b) =>
          Number(a.live) - Number(b.live) ||
          (a.by === "session" ? 0 : 1) - (b.by === "session" ? 0 : 1) ||
          live(a.row) - live(b.row) ||
          (b.row.last_seen ?? b.row.created_at) - (a.row.last_seen ?? a.row.created_at),
      )
      const taken = new Set<string>()
      const relinked: Relinked[] = []
      for (const { row, held, by, live } of pairs) {
        if (taken.has(row.id) || taken.has(held.id)) continue
        taken.add(row.id).add(held.id)
        const pair = { endpoint: row.id, from: row.handle, to: held.handle, by, ...(live ? { live: true as const } : {}) }
        if (params.dry_run === true || (live && params.live !== true)) {
          relinked.push(pair)
          continue
        }
        try {
          this.tx(() => this.retake(this.byId(row.id)!, held, true))
        } catch (error) {
          if (!(error instanceof RelayError)) throw error
          this.audit("relink_refused", row.id, null, { from: pair.from, to: pair.to, code: error.code })
          continue
        }
        this.audit("relink", row.id, null, { from: pair.from, to: pair.to, retired: held.id, by, ...(live ? { live: true } : {}) })
        relinked.push({ ...pair, retired: held.id })
      }
      return { relinked }
    })
  }

  /**
   * the endpoint's handle set to `value`, with the stored `ep:` and `fleet:` selectors that named it. A local offline agent holding the handle
   * is taken over when it held the same harness session, or with `takeOver` by the human at a terminal: the id of the row retired
   */
  private renameRow(row: EndpointRow, value: unknown, byHuman: boolean, takeOver = false): string | undefined {
    const handle = typeof value === "string" ? value.trim().replace(/^(?:local|me)\//, "") : ""
    if (!validHandle(handle)) throw new RelayError("invalid_params", `handle ${JSON.stringify(handle)} is not valid: lowercase letters, digits, . _ -`)
    if (findSecret(handle)) throw new RelayError("secret_refused", "the handle looks like it carries a credential")
    if (handle === row.handle) {
      this.sql.all(`UPDATE endpoints SET named = COALESCE(named, ?) WHERE id = ?`, this.now(), row.id)
      return
    }
    if (!byHuman && row.parent_ep !== null && this.policy?.defaults?.rename !== "self") {
      const parent = this.byId(row.parent_ep)
      throw new RelayError("scope_refused", `spawned by ${parent ? this.address(parent) : "another agent"}; its name is set by the spawner`)
    }
    const alias = this.aliasTarget(handle)
    if (alias && alias !== row.id) throw new RelayError("invalid_params", `${handle} is reserved: pick another name`)
    if (alias) this.sql.all(`DELETE FROM aliases WHERE handle = ?`, handle)
    const held = this.byHandle(handle)
    let retired: string | undefined
    if (held) {
      const offline = held.kind === "agent" && held.connections === 0 && presenceOf(held, this.now()) === "offline" && this.localRow(held)
      const same = held.harness_session !== null && held.harness_session === row.harness_session
      if (takeOver && !byHuman && !same) throw new RelayError("scope_refused", "only the human at a terminal takes over another endpoint")
      if (takeOver && offline && !same && !harnessFits(held.harness, row.harness ?? "cli"))
        throw new RelayError("invalid_params", `${handle} is a ${held.harness} endpoint: only an endpoint of the same harness is taken over`)
      if (!offline || held.session?.startsWith("sub:") || !(same || (takeOver && harnessFits(held.harness, row.harness ?? "cli")))) {
        const how = held.kind !== "agent" ? "reserved" : presenceOf(held, this.now()) === "offline" ? "held by an offline endpoint" : "held by a live endpoint"
        throw new RelayError("invalid_params", `${handle} is ${how}: pick another name${offline ? ", or take it over with --take-over from a terminal" : ""}`)
      }
      retired = this.takeOver(row, held, same ? "session" : "human")
    }
    this.moveHandle(row, handle)
    return retired
  }

  /** `row`'s handle set to the free `handle`, with the grants and stored `ep:` and `fleet:` selectors that named it, named now */
  private moveHandle(row: EndpointRow, handle: string): void {
    const from = row.handle
    const reconcile = this.policy?.groups?.length && this.groupAuthorityChange(row.id, true)
    this.sql.all(`UPDATE endpoints SET handle = ?, named = ? WHERE id = ?`, handle, this.now(), row.id)
    if (reconcile) reconcile()
    this.sql.all(`UPDATE grants SET name = ? WHERE used_by = ? AND name = ?`, handle, row.id, from)
    for (const prefix of this.byId(row.id)!.parent_ep === null ? ["ep:", "fleet:"] : ["ep:"]) {
      const [a, b] = [JSON.stringify(`${prefix}${from}`), JSON.stringify(`${prefix}${handle}`)]
      for (const [table, column] of [
        ["endpoints", "rules"],
        ["endpoints", "caps"],
        ["groups", "rules"],
        ["grants", "caps"],
      ] as const)
        this.sql.all(`UPDATE ${table} SET ${column} = REPLACE(${column}, ?, ?) WHERE instr(${column}, ?) > 0`, a, b, a)
    }
    this.renamedHandle(from, handle)
    this.audit("rename", row.id, null, { from, to: handle })
  }

  /** `row`, a root, and its subtree moved to where a grant placed `held`: under its parent, bound by its caps as well as its own */
  private placeAs(row: EndpointRow, held: EndpointRow): void {
    if (this.ancestorsOf(held).includes(row.id))
      throw new RelayError("scope_refused", `${this.address(held)} sits under ${this.address(row)}: a session cannot go under its own descendant`)
    const depth = held.depth ?? 1
    const deepest = one<{ d: number | null }>(this.sql, `SELECT MAX(depth) AS d FROM endpoints WHERE tree = ?`, row.id)?.d ?? 0
    if (deepest + depth > LIMITS.depthMax)
      throw new RelayError("scope_refused", `${this.address(row)} would sit deeper than ${LIMITS.depthMax} where ${this.address(held)} sits`)
    const tree = held.tree ?? held.parent_ep
    this.sql.all(`UPDATE endpoints SET tree = ?, depth = depth + ? WHERE tree = ?`, tree, depth, row.id)
    this.sql.all(`UPDATE endpoints SET tree = ?, parent_ep = ?, depth = ? WHERE id = ?`, tree, held.parent_ep, depth, row.id)
    const [own, its] = [this.capsOf(row), this.capsOf(held)]
    this.saveCaps(row.id, { ...own, caps: [...own.caps, ...its.caps], allow: { ...its.allow, ...own.allow } })
    this.placementChanged(row.id)
  }

  /**
   * `row` takes over `held`, an offline local agent, and retires it: `held`'s subtree, unread mail, grants, groups and harness session move to
   * `row`, which takes `held`'s place, a hand-made link or a grant's, when it is an unlinked root itself. Its handle is then free for `row`
   */
  private takeOver(row: EndpointRow, held: EndpointRow, by: "human" | "session"): string {
    if (this.ancestorsOf(row).includes(held.id))
      throw new RelayError("scope_refused", `${this.address(row)} sits under ${this.address(held)}: it cannot take over its own ancestor`)
    if (row.parent_ep === null && row.parent_addr === null && held.parent_addr !== null)
      this.sql.all(`UPDATE endpoints SET parent_addr = ?, linked = ? WHERE id = ?`, held.parent_addr, held.linked, row.id)
    else if (row.parent_ep === null && row.parent_addr === null && held.linked !== null && held.parent_ep !== null) {
      const parent = this.byId(held.parent_ep)
      if (parent) this.link(row, parent, { by: this.address(row), auth: by })
    } else if (row.parent_ep === null && row.parent_addr === null && held.parent_ep !== null && this.byId(held.parent_ep)) this.placeAs(row, held)
    const place = this.byId(row.id)!
    const shift = (place.depth ?? 0) - (held.depth ?? 0)
    const below = `WITH RECURSIVE below(id) AS (SELECT id FROM endpoints WHERE parent_ep = ? UNION SELECT e.id FROM endpoints e JOIN below b ON e.parent_ep = b.id)`
    const deepest = one<{ d: number | null }>(this.sql, `${below} SELECT MAX(depth) AS d FROM endpoints WHERE id IN (SELECT id FROM below)`, held.id)?.d
    if (deepest != null && deepest + shift > LIMITS.depthMax)
      throw new RelayError("scope_refused", `${this.address(held)}'s children would sit deeper than ${LIMITS.depthMax} under ${this.address(place)}`)
    this.sql.all(`${below} UPDATE endpoints SET tree = ?, depth = depth + ? WHERE id IN (SELECT id FROM below)`, held.id, place.tree ?? place.id, shift)
    const children = this.sql.all<{ id: string }>(`UPDATE endpoints SET parent_ep = ? WHERE parent_ep = ? RETURNING id`, row.id, held.id).length
    this.sql.all(`UPDATE deliveries SET endpoint = ? WHERE endpoint = ? AND acked_at IS NULL`, row.id, held.id)
    this.transferIdentity(row, held)
    this.audit("take_over", row.id, null, { from: row.handle, to: held.handle, retired: held.id, children, by })
    return held.id
  }

  private transferIdentity(row: EndpointRow, held: EndpointRow): void {
    this.sql.all(`UPDATE messages SET from_ep = ? WHERE from_ep = ? AND decision IS NOT NULL AND expires_at > ?`, row.id, held.id, this.now())
    this.sql.all(`UPDATE grants SET issuer = ? WHERE issuer = ?`, row.id, held.id)
    this.sql.all(`UPDATE grants SET under = ? WHERE under = ?`, row.id, held.id)
    this.sql.all(`UPDATE grants SET used_by = ? WHERE used_by = ?`, row.id, held.id)
    this.sql.all(
      `DELETE FROM spawn_via AS old WHERE spawner = ? AND EXISTS (SELECT 1 FROM spawn_via AS newer WHERE newer.spawner = ? AND newer.name = old.name AND newer.created_at > old.created_at)`,
      held.id,
      row.id,
    )
    this.sql.all(`DELETE FROM spawn_via WHERE spawner = ? AND name IN (SELECT name FROM spawn_via WHERE spawner = ?)`, row.id, held.id)
    this.sql.all(`UPDATE spawn_via SET spawner = ? WHERE spawner = ?`, row.id, held.id)
    this.sql.all(`UPDATE groups SET owner = ? WHERE owner = ?`, row.id, held.id)
    this.sql.all(
      `INSERT OR IGNORE INTO group_members (name, endpoint, added_by, at) SELECT name, ?, added_by, at FROM group_members WHERE endpoint = ?`,
      row.id,
      held.id,
    )
    this.sql.all(`DELETE FROM group_members WHERE endpoint = ?`, held.id)
    this.sql.all(
      `UPDATE endpoints SET harness_session = ?, harness_transcript = ? WHERE id = ? AND harness_session IS NULL`,
      held.harness_session,
      held.harness_transcript,
      row.id,
    )
    this.sql.all(`DELETE FROM aliases WHERE endpoint = ?`, held.id)
    this.sql.all(
      `UPDATE endpoints SET ${RESET_REPORTS}, handle = ?, process_key = NULL, session = NULL, session_key = NULL, token_hash = NULL WHERE id = ?`,
      `${GONE_PREFIX}${held.id}`,
      held.id,
    )
    this.placementChanged(held.id, row.id)
    this.objRelease(held.id)
    this.wakeDone(held.id, "retired")
    this.dropPeek(held.id)
  }

  /** a local agent's handle moved from `from` to `to`: a subclass updates what names it on another machine's rows */
  protected renamedHandle(_from: string, _to: string): void {}

  /**
   * a session leaves: it lets go of its session and token and shows offline, its mail kept; a later join takes it back. An agent leaves only
   * itself, the human at a terminal any local root or linked agent. A spawned worker stays joined while it runs
   */
  leaveSession(actor: ScopeActor, params: { endpoint?: unknown } = {}): { endpoint: EndpointView; session: string | null } {
    return this.scopeTx(() => {
      const me = this.actorRow(actor)
      if (actor.kind === "human") this.needTerminal(actor, me, params.endpoint)
      else if (actor.auth === "lineage") throw new RelayError("scope_refused", "only the session itself leaves: run this from the session's own shell")
      const target = params.endpoint === undefined ? me : this.resolve(params.endpoint)
      if (actor.kind !== "human" && target.id !== me.id) throw new RelayError("scope_refused", "an agent leaves only for itself")
      if (target.kind !== "agent" || !this.localRow(target)) throw new RelayError("invalid_params", "only a local agent endpoint can leave")
      if (target.parent_ep !== null && target.linked === null) {
        const parent = this.byId(target.parent_ep)
        throw new RelayError("scope_refused", `spawned by ${parent ? this.address(parent) : "another agent"}; a spawned worker stays joined while it runs`)
      }
      this.sql.all(
        `UPDATE endpoints SET ${RESET_REPORTS}, process_key = NULL, session = NULL, session_key = NULL, token_hash = NULL, hook_seen = NULL, hook_ended = ?, wake = NULL, hold_ref = NULL WHERE id = ?`,
        this.now(),
        target.id,
      )
      this.sql.all(`DELETE FROM aliases WHERE endpoint = ?`, target.id)
      this.wakeDone(target.id, "leave")
      this.audit("leave", target.id, null, { handle: target.handle })
      return { endpoint: this.whoami(target.id), session: target.session ?? target.session_key }
    })
  }

  /** the harness session key an endpoint holds, if any */
  sessionOf(endpoint: string): string | null {
    return this.byId(endpoint)?.session ?? null
  }

  /**
   * marks a local agent hibernated by `wake`, the provider whose wake hook resumes it, with its opaque `ref` and the seconds a wake takes
   * (`eta_s`); `none` clears it. The agent's own session or the human (no terminal needed: a provider's daemon has none) naming the endpoint.
   * `known` is whether a waker is configured for a provider
   */
  hibernate(
    actor: ScopeActor,
    params: { endpoint?: unknown; id?: unknown; wake?: unknown; ref?: unknown; eta_s?: unknown },
    options: { known?: (provider: string) => boolean } = {},
  ): { endpoint: EndpointView } {
    const me = this.actorRow(actor)
    const set = this.hibernation(params, options)
    if (actor.kind === "endpoint" && actor.auth === "lineage")
      throw new RelayError("scope_refused", "only the session itself hibernates: run this from the session's own shell")
    if (params.endpoint === undefined && me.kind !== "agent") throw new RelayError("invalid_params", "the human names the endpoint")
    if (params.id !== undefined && (typeof params.id !== "string" || params.endpoint === undefined))
      throw new RelayError("invalid_params", "id is the id of the endpoint named by endpoint")
    const target = params.endpoint === undefined ? me : this.resolve(params.endpoint)
    if (params.id !== undefined && target.id !== params.id) throw new RelayError("not_found", `${String(params.endpoint)} is not endpoint ${params.id}`)
    if (actor.kind === "endpoint" && target.id !== me.id) throw new RelayError("scope_refused", "an agent hibernates only itself")
    if (target.kind !== "agent" || !this.localRow(target)) throw new RelayError("invalid_params", "only a local agent endpoint hibernates")
    if (set.wake === SPAWN_PROVIDER && (target.hold_ref === null || set.ref !== target.hold_ref))
      throw new RelayError("invalid_params", `${SPAWN_PROVIDER} hibernates only a durably held worker, with the ref its hold gave`)
    return { endpoint: this.setHibernation(me, target, set) }
  }

  /** the human marks every live local agent but subagents hibernated by one provider, as before suspending the machine they run on */
  hibernateAll(
    actor: ScopeActor,
    params: { wake?: unknown; ref?: unknown; eta_s?: unknown },
    options: { known?: (provider: string) => boolean } = {},
  ): { endpoints: EndpointView[] } {
    const me = this.actorRow(actor)
    if (actor.kind !== "human") throw new RelayError("scope_refused", "only the human hibernates every agent")
    const set = this.hibernation(params, options)
    if (set.wake === SPAWN_PROVIDER) throw new RelayError("invalid_params", `${SPAWN_PROVIDER} hibernates only a durably held worker, by its own ref`)
    const now = this.now()
    const targets = this.sql
      .all<EndpointRow>(
        `SELECT * FROM endpoints WHERE kind = 'agent' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'
         AND (session IS NULL OR substr(session, 1, 4) != 'sub:') ORDER BY handle`,
      )
      .filter((row) => this.localRow(row) && (set.wake === "none" ? row.hibernate !== null : presenceOf(row, now) !== "offline"))
    return { endpoints: targets.map((row) => this.setHibernation(me, row, set)) }
  }

  private hibernation(
    params: { wake?: unknown; ref?: unknown; eta_s?: unknown },
    options: { known?: (provider: string) => boolean },
  ): { wake: string; ref: string | null; eta: number | null } {
    const wake = params?.wake
    if (typeof wake !== "string" || (wake !== "none" && !WAKE_PROVIDER.test(wake)))
      throw new RelayError("invalid_params", "wake is a provider name (lowercase letters, digits and hyphens, at most 32) or none")
    const ref = params.ref === undefined || params.ref === null ? null : this.wakeRef(params.ref)
    let eta: number | null = null
    if (params.eta_s !== undefined && params.eta_s !== null) {
      if (typeof params.eta_s !== "number" || !Number.isInteger(params.eta_s) || params.eta_s < 1 || params.eta_s > LIMITS.wakeEtaMaxS)
        throw new RelayError("invalid_params", `eta_s is a whole number of seconds from 1 to ${LIMITS.wakeEtaMaxS}`)
      eta = params.eta_s
    }
    if (wake !== "none" && options.known && !options.known(wake)) throw new RelayError("invalid_params", `no waker ${wake} is configured`)
    return { wake, ref, eta }
  }

  /** a provider's opaque reference to a session: at most LIMITS.wakeRefChars characters, no control characters, no credential */
  private wakeRef(value: unknown): string {
    if (typeof value !== "string" || value.length > LIMITS.wakeRefChars || /[\u0000-\u001f\u007f]/.test(value))
      throw new RelayError("invalid_params", `ref is a string of at most ${LIMITS.wakeRefChars} characters with no control characters`)
    if (findSecret(value)) throw new RelayError("secret_refused", "the wake ref looks like it carries a credential")
    return value
  }

  /** the broker's own tasks mark a local agent hibernated by `wake` with `ref`, or clear it with `none`; audited `{by: "broker"}` */
  brokerHibernate(endpoint: string, params: { wake: unknown; ref?: unknown }, options: { known?: (provider: string) => boolean } = {}): EndpointView {
    const set = this.hibernation(params, options)
    const target = this.byId(endpoint)
    if (target?.kind !== "agent" || !this.localRow(target)) throw new RelayError("invalid_params", "only a local agent endpoint hibernates")
    if (set.wake === SPAWN_PROVIDER) throw new RelayError("invalid_params", `${SPAWN_PROVIDER} hibernates only a durably held worker, by its own ref`)
    return this.setHibernation("broker", target, set)
  }

  /** an in-process subagent row of its root's current session (`sub:<id>:<root session>`), however long ago it was active */
  private currentSubagent(row: EndpointRow): boolean {
    const root = row.parent_ep ? this.byId(row.parent_ep) : undefined
    if (!root || !row.session) return false
    const owner = row.session.slice(row.session.indexOf(":", 4) + 1)
    const key = root.session ?? root.id
    return owner === key || (row.session.length === 128 && key.startsWith(owner))
  }

  /** the local agents, retired and in-process subagent rows aside, as the broker's own tasks read them */
  localAgents(): LocalAgent[] {
    return this.pass(() => this.localAgentsNow())
  }

  private localAgentsNow(): LocalAgent[] {
    const now = this.now()
    const rows = this.sql
      .all<EndpointRow>(
        `SELECT * FROM endpoints WHERE kind = 'agent' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'
         AND (session IS NULL OR substr(session, 1, 4) != 'sub:') ORDER BY handle`,
      )
      .filter((row) => this.localRow(row))
    const children = new Map<string, number>()
    for (const { parent, n } of this.sql.all<{ parent: string; n: number }>(
      `SELECT parent_ep AS parent, COUNT(*) AS n FROM endpoints WHERE parent_ep IS NOT NULL AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'
       AND (session IS NULL OR substr(session, 1, 4) != 'sub:') GROUP BY parent_ep`,
    ))
      children.set(parent, n)
    const subagents = new Map<string, number>()
    for (const row of this.sql.all<EndpointRow>(
      `SELECT * FROM endpoints WHERE kind = 'agent' AND parent_ep IS NOT NULL AND substr(session, 1, 4) = 'sub:' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'
       AND (status_state IS NULL OR status_state != 'done')`,
    ))
      if (this.currentSubagent(row)) subagents.set(row.parent_ep!, (subagents.get(row.parent_ep!) ?? 0) + 1)
    const handedBack = new Set(
      this.sql.all<{ used_by: string }>(`SELECT DISTINCT used_by FROM grants WHERE used_by IS NOT NULL AND handback IS NOT NULL`).map((row) => row.used_by),
    )
    const unread = new Map(
      this.sql
        .all<{ endpoint: string; at: number | null }>(
          `SELECT d.endpoint AS endpoint, MAX(m.created_at) AS at FROM deliveries d JOIN messages m ON m.id = d.message_id
           WHERE d.acked_at IS NULL AND d.expires_at > ? GROUP BY d.endpoint`,
          now,
        )
        .map((row) => [row.endpoint, row.at]),
    )
    const memo = this.passMemo
    if (memo) for (const row of rows) memo.rows.set(row.id, row)
    return rows.map((row) => {
      const parent = row.parent_ep ? this.byId(row.parent_ep) : undefined
      return {
        id: row.id,
        address: this.address(row),
        handle: row.handle,
        harness: row.harness,
        cwd: row.cwd,
        parent: parent ? this.address(parent) : row.parent_addr,
        children: children.get(row.id) ?? 0,
        subagents: subagents.get(row.id) ?? 0,
        harness_session: row.harness_session,
        harness_origin: row.harness_origin,
        surface: row.surface,
        state: row.status_state,
        presence: this.presence(row, now),
        historic: this.historic(row, now),
        worked_at: iso(Math.max(row.created_at, row.hook_seen ?? 0, row.last_received_at ?? 0, row.mail_at ?? 0))!,
        mail_at: iso(row.mail_at),
        connections: row.connections,
        hibernate: row.hibernate,
        unread: unread.has(row.id),
        unread_at: iso(unread.get(row.id) ?? null),
        handed_back: handedBack.has(row.id),
      }
    })
  }

  private setHibernation(me: EndpointRow | "broker", target: EndpointRow, set: { wake: string; ref: string | null; eta: number | null }): EndpointView {
    const address = this.address(target)
    const by = me === "broker" ? me : this.address(me)
    if (set.wake === "none") {
      if (target.hibernate !== null) {
        this.clearHibernation(target.id)
        this.audit("unhibernate", target.id, null, { by, target: address })
      }
      return this.view(this.byId(target.id)!)
    }
    if (revivable(target) && target.hibernate === set.wake && target.wake_ref === set.ref) {
      this.sql.all(`UPDATE endpoints SET wake_tried = NULL WHERE id = ?`, target.id)
      return this.view(this.byId(target.id)!)
    }
    const again = target.hibernate === set.wake && target.wake_ref === set.ref && target.hibernated_at !== null
    this.clearHibernation(target.id)
    this.sql.all(
      `UPDATE endpoints SET hibernate = ?, wake_ref = ?, wake_eta = ?, hibernated_at = ?, hold_ref = NULL, revive = ? WHERE id = ?`,
      set.wake,
      set.ref,
      set.eta,
      again ? target.hibernated_at : this.now(),
      reviveVia(set.ref, set.wake),
      target.id,
    )
    this.audit("hibernate", target.id, null, { by, target: address, provider: set.wake })
    return this.view(this.byId(target.id)!)
  }

  /**
   * the held spawn `endpoint` whose holding connection closed without a hibernate or spawn_end, or, with none named (the broker starting after
   * a crash or reboot), every endpoint a durable spawn held: hibernated by the built-in provider {@link SPAWN_PROVIDER} with the spawn's durable
   * ref, audited `hibernate {by: "broker"}`. The endpoints it hibernated
   */
  hibernateHeld(endpoint?: string): EndpointView[] {
    return this.tx(() => {
      const rows = this.sql.all<EndpointRow>(
        `SELECT * FROM endpoints WHERE kind = 'agent' AND hold_ref IS NOT NULL AND hibernate IS NULL AND wakers <= 1 AND (? IS NULL OR id = ?) ORDER BY handle`,
        endpoint ?? null,
        endpoint ?? null,
      )
      return rows
        .filter((row) => this.localRow(row))
        .map((row) => {
          this.clearHibernation(row.id)
          this.sql.all(
            `UPDATE endpoints SET hibernate = ?, wake_ref = hold_ref, hold_ref = NULL, hibernated_at = ?, revive = ? WHERE id = ?`,
            SPAWN_PROVIDER,
            this.now(),
            reviveVia(row.hold_ref, SPAWN_PROVIDER),
            row.id,
          )
          this.audit("hibernate", row.id, null, { by: "broker", target: this.address(row), provider: SPAWN_PROVIDER })
          return this.view(this.byId(row.id)!)
        })
    })
  }

  /**
   * the wake hook run a delivery to a hibernated local agent is due, recorded as tried; for a broker wake, its waker's run, with the harness
   * session as the ref. None while it is neither hibernated nor has a broker wake and a harness session, has no unread
   * message (hibernated by any provider but {@link SPAWN_PROVIDER}, none that arrived since it hibernated: older mail stays queued), ran within LIMITS.wakeDebounceS (after failures, a doubling backoff up to LIMITS.wakeBackoffMaxS), or the provider declined a
   * wake for the newest unread message or for another from its sender. The newest unread message's metadata only, never its body
   */
  wakeDue(endpoint: string, now = this.now()): WakeJob | null {
    this.settleRevived(now, endpoint)
    const row = this.byId(endpoint)
    if (!row || (!row.hibernate && !(brokerWake(row) && row.harness_session)) || row.kind !== "agent" || !this.localRow(row)) return null
    if (row.wake_tried !== null) {
      const waitS = row.wake_fails > 0 ? Math.min(LIMITS.wakeDebounceS * 2 ** row.wake_fails, LIMITS.wakeBackoffMaxS) : LIMITS.wakeDebounceS
      if (now - row.wake_tried < waitS * 1000) return null
    }
    const newest = one<{ id: string; from_ep: string; kind: MessageKind; thread: string; created_at: number }>(
      this.sql,
      `SELECT m.id, m.from_ep, m.kind, m.thread, m.created_at FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint = ? AND d.acked_at IS NULL AND d.expires_at > ? AND m.created_at >= ? ORDER BY d.seq DESC LIMIT 1`,
      endpoint,
      now,
      row.hibernate && row.hibernate !== SPAWN_PROVIDER ? (row.hibernated_at ?? 0) : 0,
    )
    if (!newest) return null
    if (row.wake_declined !== null && (newest.id === row.declined_message || newest.from_ep === row.declined_from)) return null
    const unread = one<{ n: number }>(
      this.sql,
      `SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?`,
      endpoint,
      now,
    )!.n
    const ticket = row.hibernate === SPAWN_PROVIDER || (row.hibernate && row.revive) || brokerWake(row) ? `kwt_${randomHex(32)}` : undefined
    const previous: string[] = revivable(row) ? JSON.parse(row.wake_tickets ?? "[]") : []
    if (revivable(row) && row.wake_ticket) previous.push(row.wake_ticket)
    this.sql.all(
      `UPDATE endpoints SET wake_tried = ?, wake_ticket = ?, wake_tickets = ? WHERE id = ?`,
      now,
      ticket ? this.hash(ticket) : null,
      previous.length ? JSON.stringify(previous.slice(-REVIVE_TICKETS_KEPT)) : null,
      endpoint,
    )
    const sender = this.byId(newest.from_ep)
    return {
      endpoint,
      address: this.address(row),
      handle: row.handle,
      provider: row.hibernate ?? row.wake!,
      ref: row.hibernate ? row.wake_ref : row.harness_session,
      ...(row.hibernate && row.harness_session ? { session: row.harness_session } : {}),
      message: { id: newest.id, from: sender ? this.address(sender) : null, kind: newest.kind, thread: newest.thread, created_at: iso(newest.created_at)! },
      unread,
      ...(ticket ? { ticket } : {}),
    }
  }

  /**
   * how a wake hook run ended, audited without the ref: a failure counts toward the backoff and shows `wake_failed` while the message stays
   * queued; a decline (`declined`, for the message `message`) shows `wake_declined`, counts toward nothing and holds further runs for that
   * message and its sender until a newer message of another sender or a new hibernate; a success resets both (the hibernation clears once the
   * session claims its endpoint again). A broker wake's run spends its ticket, and a success lets the next delivery run it at once. Whether
   * the shown note changed
   */
  wakeResult(
    endpoint: string,
    result: { ok: boolean; code?: number | null; error?: string | null; ms: number; declined?: WakeDecline; message?: string },
  ): boolean {
    const row = this.byId(endpoint)
    if (!row) return false
    const error = result.error ? redactSecrets(stripControl(result.error).replace(/\s+/g, " ").trim()).slice(0, 200) : null
    const declined = result.ok ? null : wakeDeclineOf(result.declined)
    this.audit("wake", endpoint, null, {
      target: this.address(row),
      provider: row.hibernate ?? row.wake,
      ok: result.ok,
      ...(result.code !== undefined && result.code !== null ? { code: result.code } : {}),
      ms: Math.max(0, Math.round(result.ms)),
      ...(declined ? { declined } : error ? { error } : {}),
    })
    if (!row.hibernate) this.sql.all(`UPDATE endpoints SET wake_ticket = NULL${result.ok ? ", wake_tried = NULL" : ""} WHERE id = ?`, endpoint)
    if (!row.hibernate && !brokerWake(row)) return false
    if (declined) {
      const message = result.message ? one<{ from_ep: string }>(this.sql, `SELECT from_ep FROM messages WHERE id = ?`, result.message) : undefined
      this.sql.all(
        `UPDATE endpoints SET wake_declined = ?, declined_message = ?, declined_from = ?, wake_note = NULL, wake_tried = NULL WHERE id = ?`,
        declined,
        result.message ?? null,
        message?.from_ep ?? null,
        endpoint,
      )
      return declined !== row.wake_declined || row.wake_note !== null
    }
    const note = result.ok
      ? null
      : `wake_failed: ${(error ?? (result.code !== undefined && result.code !== null ? `exit ${result.code}` : "failed")).slice(0, 120)}`
    this.sql.all(
      `UPDATE endpoints SET wake_fails = ${result.ok ? "0" : "wake_fails + 1"}, wake_note = ?, wake_declined = NULL, declined_message = NULL, declined_from = NULL WHERE id = ?`,
      note,
      endpoint,
    )
    return note !== row.wake_note || row.wake_declined !== null
  }

  /** whether the row shows hibernated: a subclass also counts what another machine mirrored */
  protected hibernated(row: EndpointRow): boolean {
    return row.hibernate !== null
  }

  /** a revivable row a ticketed wake run resumed: its session's `session_start` leaves the tickets to the shim's ticketed claim */
  private awaitsTicket(row: EndpointRow): boolean {
    return revivable(row) && row.wake_ticket !== null
  }

  /**
   * revivable rows whose resumed session's hooks have run for LIMITS.restartGraceS since its `session_start` with no ticketed claim landing:
   * the session is back, so the hibernation clears
   */
  private settleRevived(now: number, endpoint?: string): void {
    const rows = this.sql.all<{ id: string }>(
      `SELECT id FROM endpoints WHERE ${endpoint === undefined ? "" : "id = ? AND "}kind = 'agent' AND hibernate IS NOT NULL AND revive IS NOT NULL
       AND wake_ticket IS NOT NULL AND hook_ended IS NULL AND hook_seen >= wake_tried AND wake_tried <= ?`,
      ...(endpoint === undefined ? [] : [endpoint]),
      now - LIMITS.restartGraceS * 1000,
    )
    for (const row of rows) this.wakeDone(row.id, "session_start")
  }

  /** the hibernated session is back, or gone: its hibernation clears */
  private wakeDone(endpoint: string, how: string): void {
    const row = this.byId(endpoint)
    if (!row?.hibernate) return
    this.clearHibernation(endpoint)
    this.audit("wake_done", endpoint, null, { target: this.address(row), how })
  }

  private clearHibernation(endpoint: string): void {
    this.sql.all(
      `UPDATE endpoints SET hibernate = NULL, wake_ref = NULL, wake_eta = NULL, hibernated_at = NULL, wake_tried = NULL, wake_fails = 0, wake_note = NULL,
       wake_declined = NULL, declined_message = NULL, declined_from = NULL, wake_ticket = NULL, wake_tickets = NULL, revive = NULL WHERE id = ?`,
      endpoint,
    )
  }

  // messages

  /**
   * `origin.tty` is recorded on messages the human inbox sends: whether its client said a terminal was attached. `origin.unverified`: the human
   * sends without a terminal, so the scopes check it like any unplaced sender
   */
  /** the first per-recipient check a send or publish from `sender` to `recipient` fails: pair pause, burst, pair rates, policy, inbox capacity */
  private recipientRefusal(
    sender: EndpointRow,
    recipient: EndpointRow,
    kind: MessageKind,
    parent: MessageRow | undefined,
    now: number,
  ): { code: RelayError["code"]; message: string; retry?: number; detail: Record<string, unknown> } | null {
    const from = sender.id
    const refused = (code: RelayError["code"], message: string, retry?: number, detail: Record<string, unknown> = {}) => ({
      code,
      message,
      ...(retry !== undefined ? { retry } : {}),
      detail,
    })
    const pair = [this.address(sender), this.address(recipient)] as const
    const blocked = one<{ until: number }>(this.sql, `SELECT until FROM blocks WHERE pair = ? AND until > ?`, pairKey(from, recipient.id), now)
    if (blocked) {
      return refused(
        "loop_guard",
        `messages between ${pair[0]} and ${pair[1]} are paused: they went back and forth too often`,
        Math.ceil((blocked.until - now) / 1000),
        {
          to: [pair[1]],
          until: iso(blocked.until),
        },
      )
    }
    const retry = (first: number | null, windowS: number) => Math.max(1, Math.ceil(((first ?? now) + windowS * 1000 - now) / 1000))
    const burst = Number.isFinite(this.rates.pairBurst) ? this.pairBurst(from, recipient.id, now) : { n: 0, first: null }
    if (burst.n >= this.rates.pairBurst) {
      const after = retry(burst.first, LIMITS.pairBurstWindowS)
      return refused(
        "rate_limited",
        `${burst.n + 1} messages between ${pair[0]} and ${pair[1]} in ${LIMITS.pairBurstWindowS} s (limit ${this.rates.pairBurst}): pausing this pair; retry after ${after} s`,
        after,
        { to: [pair[1]], limit: this.rates.pairBurst, window_s: LIMITS.pairBurstWindowS },
      )
    }
    for (const [limit, windowS] of [
      [this.rates.pairPerMinute, 60],
      [this.rates.pairPerHour, 3600],
    ] as const) {
      if (!Number.isFinite(limit)) continue
      const recent = one<{ n: number; first: number | null }>(
        this.sql,
        `SELECT COUNT(*) AS n, MIN(at) AS first FROM pair_events WHERE from_ep = ? AND to_ep = ? AND at > ?`,
        from,
        recipient.id,
        now - windowS * 1000,
      )!
      if (recent.n >= limit) {
        const after = retry(recent.first, windowS)
        return refused(
          "rate_limited",
          `${recent.n + 1} messages from ${pair[0]} to ${pair[1]} in ${windowS} s (limit ${limit}): retry after ${after} s`,
          after,
          {
            to: [pair[1]],
            limit,
            window_s: windowS,
          },
        )
      }
    }
    const refusal = policyRefusal(this.policy, this.subject(sender), this.subject(recipient), this.policyBound)
    if (refusal) return refused("policy_refused", `${refusal} (${pair[1]})`, undefined, { to: [pair[1]] })
    const firstReply =
      kind === "reply" &&
      parent?.from_ep === recipient.id &&
      (this.askedHuman(parent, sender) || one(this.sql, `SELECT 1 FROM deliveries WHERE message_id = ? AND endpoint = ?`, parent.id, from) !== undefined) &&
      one(this.sql, `SELECT 1 FROM messages WHERE reply_to = ? AND from_ep = ? AND kind = 'reply'`, parent.id, from) === undefined
    if (!firstReply) {
      const unacked = one<{ n: number }>(
        this.sql,
        `SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?`,
        recipient.id,
        now,
      )!.n
      if (unacked >= LIMITS.inboxMax)
        return refused("inbox_full", `${pair[1]} has ${unacked} unread messages`, undefined, { to: [pair[1]], limit: LIMITS.inboxMax })
    }
    return null
  }

  /** a send's or publish's thread and causal hop, refused past the hop and thread limits and the daily cap */
  private chain(
    sender: EndpointRow,
    senderTty: number | null,
    parent: MessageRow | undefined,
    requestedThread: string | null,
    now: number,
    addressed: string[],
    about: { topic?: string } = {},
    objectives = false,
  ): { thread: string; hop: number } {
    const from = sender.id
    const thread = parent?.thread ?? requestedThread ?? newId("thr", now)
    const causal = sender.last_received_at !== null && sender.last_received_at >= now - LIMITS.causalWindowS * 1000 ? (sender.last_received_hop ?? 0) + 1 : 0
    const hop = senderTty === 1 && !this.capEverySender ? 0 : Math.max(parent ? parent.hop + 1 : 0, causal)
    if (hop > this.rates.hopMax) {
      const chain = parent ? `this reply would be hop ${hop} of a reply chain` : `this message would be hop ${hop} of a chain of agent messages`
      throw this.refuse(
        from,
        "loop_guard",
        `${chain} (limit ${this.rates.hopMax}): agents may be answering each other in a loop; stop and report to your user`,
        undefined,
        {
          to: addressed,
          ...about,
          hop,
          limit: this.rates.hopMax,
          thread,
        },
      )
    }
    const inThread = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM messages WHERE thread = ?`, thread)!.n
    if (inThread > 0 && !parent && !(objectives && (thread.startsWith("obj:") || thread.startsWith("chat:"))) && !this.member(thread, from))
      throw new RelayError("not_found", `no thread ${thread} to continue`)
    if (inThread >= this.rates.threadMax)
      throw this.refuse(from, "loop_guard", `thread ${thread} reached ${this.rates.threadMax} messages`, undefined, {
        to: addressed,
        ...about,
        limit: this.rates.threadMax,
        thread,
      })
    const today = !Number.isFinite(this.rates.userPerDay)
      ? 0
      : this.capEverySender
        ? sender.kind === "system"
          ? 0
          : one<{ n: number }>(
              this.sql,
              `SELECT COUNT(*) AS n FROM messages WHERE created_at >= ? AND from_ep IN (SELECT id FROM endpoints WHERE kind != 'system')`,
              now - 86_400_000,
            )!.n
        : senderTty === 1
          ? 0
          : one<{ n: number }>(
              this.sql,
              `SELECT COUNT(*) AS n FROM messages WHERE created_at >= ? AND (from_ep IN (SELECT id FROM endpoints WHERE kind = 'agent') OR sender_tty = 0)`,
              now - 86_400_000,
            )!.n
    if (today >= this.rates.userPerDay)
      throw this.refuse(from, "rate_limited", `${this.rates.userPerDay} messages in the last day`, 3600, {
        to: addressed,
        ...about,
        limit: this.rates.userPerDay,
        window_s: 86_400,
      })
    return { thread, hop }
  }

  /** the checks every send and publish makes on its own fields, in order, before it resolves any recipient */
  private sendFields(from: string, params: SendParams, origin: { tty?: boolean; unverified?: boolean; decided?: Decided }) {
    const sender = this.mustEndpoint(from)
    const senderTty = sender.kind === "human" ? (origin.tty === true ? 1 : 0) : null
    const unverified = sender.kind === "human" && origin.unverified === true
    const now = this.now()
    const clientId = cleanText(params.client_id, "client_id", 128)
    const body = params.body
    if (typeof body !== "string") throw new RelayError("invalid_params", "body must be a string")
    const bytes = utf8Bytes(body)
    if (bytes > LIMITS.bodyBytes) throw new RelayError("too_large", `the body is ${bytes} bytes, more than ${LIMITS.bodyBytes}`)
    const kind = params.kind ?? "message"
    if (!MESSAGE_KINDS.includes(kind)) throw new RelayError("invalid_params", `kind must be one of ${MESSAGE_KINDS.join(", ")}`)
    const dataClass = params.data_class ?? "public"
    if (dataClass !== "public" && dataClass !== "private") throw new RelayError("invalid_params", "data_class must be public or private")
    if (params.require_reply !== undefined && typeof params.require_reply !== "boolean")
      throw new RelayError("invalid_params", "require_reply must be true or false")
    if (params.require_reply === true && kind !== "request") throw new RelayError("invalid_params", "require_reply goes only on a request (swarm ask)")
    const mime = cleanText(params.mime, "mime", 64) ?? "text/markdown"
    const ttl = params.ttl_s ?? LIMITS.ttlDefaultS
    if (!Number.isInteger(ttl) || ttl < 1 || ttl > LIMITS.ttlMaxS) throw new RelayError("invalid_params", `ttl_s must be 1 to ${LIMITS.ttlMaxS}`)
    const attachments = params.attachments ?? []
    if (!Array.isArray(attachments) || attachments.length > LIMITS.attachments)
      throw new RelayError("invalid_params", `at most ${LIMITS.attachments} attachments`)
    for (const attachment of attachments) {
      if (attachment?.kind !== "path" || typeof attachment.path !== "string" || !attachment.path.startsWith("/")) {
        throw new RelayError("invalid_params", "an attachment is {kind: path, path: an absolute path}")
      }
    }
    // decided scanned each string of a decision or choice: their joined body would match across fields
    const secret = (origin.decided ? null : findSecret(body)) ?? attachments.map((a) => findSecret(a.path)).find(Boolean) ?? null
    if (secret) throw this.refuse(from, "secret_refused", `the message looks like it carries a credential (${secret}); send a reference instead`)
    return { sender, senderTty, unverified, now, clientId, body, bytes, kind, dataClass, mime, ttl, attachments }
  }

  /**
   * a send's `decision` or `choice`, and any reply to a decision (SPEC 7.14), checked where the send enters, before the judge or any routing:
   * a decision goes from an agent of this machine to its human alone and gets the body the broker writes for it; a reply to one comes from
   * that human, goes to the decision's sender alone and comes before it expires; a choice's body is `[<id>] <label>`, then the human's note.
   * The params come back without either member, which only `decided` carries on to {@link send}
   */
  decided(from: string, params: SendParams): { params: SendParams; decided?: Decided } {
    const { decision, choice, ...rest } = params
    const kind = params.kind ?? "message"
    if (decision == null && choice == null && (kind !== "reply" || params.reply_to === undefined)) return { params: rest as SendParams }
    if ((decision != null || choice != null) && !wellFormed(params))
      throw new RelayError("invalid_params", "a send with a decision or choice holds U+0000 or an unpaired surrogate")
    const sender = this.mustEndpoint(from)
    const targets = [params.to].flat()
    const target = (): EndpointRow | undefined => {
      const [only] = targets
      if (targets.length !== 1 || typeof only !== "string" || /^(group:|tree:)/.test(only.trim())) return undefined
      try {
        return this.resolve(only)
      } catch (error) {
        if (error instanceof RelayError) return undefined
        throw error
      }
    }
    const scan = (texts: (string | undefined)[], what: string) => {
      for (const text of texts) {
        const secret = text ? findSecret(text) : null
        if (secret) throw this.refuse(from, "secret_refused", `${what} looks like it carries a credential (${secret}); send a reference instead`)
      }
    }
    if (decision != null) {
      if (choice != null || kind !== "request") throw new RelayError("invalid_params", "a decision goes on a request")
      if (params.body !== undefined) throw new RelayError("invalid_params", "a decision carries no body: the broker writes it from the decision")
      const to = target()
      if (sender.kind !== "agent" || !this.localRow(sender) || to?.kind !== "human" || !this.localRow(to))
        throw new RelayError("invalid_params", "a decision goes from an agent of this machine to its human alone (to local/)")
      const stored = decisionParam(decision)
      scan([stored.type, stored.title, stored.context, ...stored.options.flatMap((o) => [o.id, o.label, o.effect]), ...(stored.refs ?? [])], "the decision")
      return { params: { ...rest, body: decisionBody(stored) } as SendParams, decided: { decision: stored } }
    }
    if (choice != null) {
      if (typeof choice !== "string" || !OPTION_ID.test(choice)) throw new RelayError("invalid_params", "choice is the id of an option of the decision")
      if (kind !== "reply" || params.reply_to === undefined) throw new RelayError("invalid_params", "a choice goes on a reply to a decision")
      if (params.body !== undefined && typeof params.body !== "string") throw new RelayError("invalid_params", "body must be a string")
    }
    const named =
      choice != null ? this.replyParent(from, params.reply_to, true) : one<MessageRow>(this.sql, `SELECT * FROM messages WHERE id = ?`, String(params.reply_to))
    const asked = storedDecision(named?.decision)
    if (choice == null && !asked) return { params: rest as SendParams }
    const parent = choice != null ? named! : this.replyParent(from, params.reply_to, true)
    const option = asked?.options.find((o) => o.id === choice)
    if (choice != null && !option) throw new RelayError("invalid_params", `${choice} is not an option of a decision ${parent.id}`)
    const to = target()
    if (!this.askedHuman(parent, sender) || !to || !this.localRow(to) || to.id !== parent.from_ep)
      throw new RelayError("invalid_params", "a reply to a decision goes from the human it asked to the decision's sender alone")
    if (parent.expires_at <= this.now()) throw new RelayError("not_found", `the decision ${parent.id} expired`)
    if (choice == null || !option) return { params: rest as SendParams }
    const note = params.body ?? ""
    scan([choice, note], "the message")
    return { params: { ...rest, body: `[${choice}] ${option.label}${note ? `\n\n${note}` : ""}` } as SendParams, decided: { choice } }
  }

  /** whether `row` is the human a stored decision `message` asked: decisions go to this machine's human alone */
  private askedHuman(message: MessageRow, row: EndpointRow): boolean {
    return storedDecision(message.decision) !== undefined && row.kind === "human" && this.localRow(row)
  }

  private sendTarget(sender: EndpointRow, address: string, replyTo: MessageRow | undefined, unverified: boolean): EndpointRow {
    return SendTargetMiss.check(address, () => {
      const row = this.resolve(address, true)
      this.checkScope(sender, row, address.trim(), replyTo, unverified)
      return row
    })
  }

  /** `origin.decided`: what {@link decided} checked; `params` never supply a decision or a choice */
  send(
    from: string,
    params: SendParams,
    origin: {
      tty?: boolean
      unverified?: boolean
      link?: "session" | "self"
      objectives?: boolean
      obj?: ObjTag
      release?: HoldRelease
      decided?: Decided
    } = {},
  ): SendResult {
    if ("link" in params) throw new RelayError("invalid_params", "link is set by the relay, not the sender")
    const { sender, senderTty, unverified, now, clientId, body, bytes, kind, dataClass, mime, ttl, attachments } = this.sendFields(from, params, origin)

    const targets = Array.isArray(params.to) ? params.to : [params.to]
    if (targets.length < 1 || targets.length > LIMITS.recipients) throw new RelayError("invalid_params", `to takes 1 to ${LIMITS.recipients} addresses`)

    const parent = params.reply_to === undefined ? undefined : this.replyParent(from, params.reply_to, kind === "reply")
    const fanOut: string[] = []
    const resolved: EndpointRow[] = []
    const unjoined = new Map<string, GrantRow>()
    for (const address of targets) {
      const text = typeof address === "string" ? address.trim() : address
      if (isTopicAddress(text)) throw new RelayError("invalid_params", `${text} is a topic: use publish`)
      if (typeof text === "string" && (text.startsWith("group:") || text === "tree:children")) {
        resolved.push(...this.expand(sender, text, kind === "reply" ? parent : undefined))
        if (text.startsWith("group:")) fanOut.push(text.slice("group:".length))
        continue
      }
      const spawned = this.unjoinedTarget(sender, address, now)
      if (spawned) {
        unjoined.set(spawned.token_hash, spawned)
        continue
      }
      resolved.push(this.sendTarget(sender, address, kind === "reply" ? parent : undefined, unverified))
    }
    const recipients = [...new Map(resolved.map((row) => [row.id, row])).values()]
    if (params.live !== undefined && typeof params.live !== "boolean") throw new RelayError("invalid_params", "live must be true or false")
    const dark = recipients.filter(
      (r) =>
        r.kind === "agent" &&
        this.presence(r, now) === "offline" &&
        (now - Math.max(r.last_seen ?? 0, r.hook_seen ?? 0) >= ASK_ENDED_GRACE_MS || (r.session === null && r.token_hash === null && r.hook_ended !== null)) &&
        !this.unjoinedSpawn(sender, r.handle, now),
    )
    const asleep = params.live === true ? recipients.filter((r) => r.kind === "agent" && r.hibernate !== null) : []
    if (params.live === true && (dark.length || asleep.length))
      throw new RelayError("not_live", `no live session holds ${[...dark, ...asleep].map((r) => this.address(r)).join(", ")}: nothing was queued`)
    const warnings = dark.map((r) => `queued: no live session holds ${this.address(r)}`)
    const pending = [...unjoined.values()].map((grant) => ({ key: pendingKey(grant.token_hash), address: `${this.user}/${grant.name}` }))
    const reached = recipients.length + pending.length
    if (reached > LIMITS.fanOutTotal) throw new RelayError("too_large", `the send reaches ${reached} endpoints, more than ${LIMITS.fanOutTotal}`)
    if (
      origin.link &&
      (sender.kind !== "agent" ||
        kind !== "request" ||
        recipients.length !== 1 ||
        pending.length ||
        recipients[0]!.kind !== "agent" ||
        !this.localRow(recipients[0]!))
    )
      throw new RelayError("invalid_params", "a link request is from an agent to one local agent")
    const requestedThread = this.threadRef(from, cleanText(params.thread, "thread", 64))
    const payloadHash = this.hash(
      JSON.stringify([
        [...recipients.map((r) => r.id), ...pending.map((p) => p.key)].sort(),
        body,
        kind,
        requestedThread,
        parent?.id ?? null,
        dataClass,
        attachments.map((a) => a.path).sort(),
        mime,
        ttl,
        params.require_reply === true,
        ...(origin.link ? [origin.link] : []),
        ...decidedKey(origin.decided),
      ]),
    )
    if (clientId) {
      const seen = one<{ result: string; payload_hash: string; created_at: number }>(
        this.sql,
        `SELECT result, payload_hash, created_at FROM idempotency WHERE from_ep = ? AND client_id = ?`,
        from,
        clientId,
      )
      if (seen && seen.created_at >= now - LIMITS.idempotencyS * 1000) {
        if (seen.payload_hash !== payloadHash) throw new RelayError("invalid_params", `client_id ${clientId} was already used for a different message`)
        const duplicate = { ...(JSON.parse(seen.result) as SendResult), duplicate: true }
        if (origin.release) this.tx(origin.release.resolve)
        return duplicate
      }
    }
    const addressed = [...recipients.map((row) => this.address(row)), ...pending.map((p) => p.address)]
    const { thread, hop } = this.chain(sender, senderTty, parent, requestedThread, now, addressed, {}, origin.objectives === true)

    for (const recipient of recipients) {
      const refusal = this.recipientRefusal(sender, recipient, kind, parent, now)
      if (refusal) throw this.refuse(from, refusal.code, refusal.message, refusal.retry, refusal.detail)
    }
    for (const { key, address } of pending) {
      const unacked = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND expires_at > ?`, key, now)!.n
      if (unacked >= LIMITS.inboxMax)
        throw this.refuse(from, "inbox_full", `${address} has ${unacked} messages waiting for it to join`, undefined, { to: [address], limit: LIMITS.inboxMax })
    }
    const treeSends = sender.kind === "agent" ? recipients.filter((r) => r.kind !== "human").length + pending.length : 0
    const tree = sender.tree ?? sender.id
    if (treeSends) this.treeGuard(sender, tree, treeSends, now, addressed)
    for (const name of fanOut) {
      if (!Number.isFinite(this.rates.groupPerMinute)) continue
      const recent = one<{ n: number; first: number | null }>(
        this.sql,
        `SELECT COUNT(*) AS n, MIN(at) AS first FROM tree_events WHERE tree = ? AND at > ?`,
        `group:${name}`,
        now - 60_000,
      )!
      if (recent.n >= this.rates.groupPerMinute) {
        throw this.refuse(
          from,
          "rate_limited",
          `${this.rates.groupPerMinute} messages to group:${name} in 60 s`,
          Math.max(1, Math.ceil(((recent.first ?? now) + 60_000 - now) / 1000)),
          {
            to: [`group:${name}`],
            limit: this.rates.groupPerMinute,
            window_s: 60,
          },
        )
      }
    }

    const result = this.tx(() => {
      origin.release?.resolve()
      if (kind === "reply" && parent && storedDecision(parent.decision)) {
        if (!this.askedHuman(parent, sender) || recipients.length !== 1 || pending.length || recipients[0]!.id !== parent.from_ep)
          throw new RelayError("invalid_params", "a reply to a decision goes from the human it asked to the decision's sender alone")
        if (parent.expires_at <= now) throw new RelayError("not_found", `the decision ${parent.id} expired`)
        if (!this.sql.all(`UPDATE messages SET answered_at = ? WHERE id = ? AND answered_at IS NULL RETURNING id`, now, parent.id).length)
          throw new RelayError("invalid_params", "this decision is already answered")
      }
      const id = newId("msg", now)
      const expires = now + ttl * 1000
      const to = targets.length === 1 ? String(targets[0]) : targets.join(",")
      this.sql.all(
        `INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, link_parent, via, obj, decision, choice)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        id,
        thread,
        parent?.id ?? null,
        kind,
        from,
        to,
        body,
        mime,
        dataClass,
        JSON.stringify(attachments.map((a) => ({ kind: "path", path: a.path }))),
        hop,
        now,
        expires,
        senderTty,
        params.require_reply === true ? 1 : null,
        origin.link ? this.address(sender) : null,
        origin.obj?.via ?? null,
        origin.obj?.obj ? JSON.stringify(origin.obj.obj) : null,
        origin.decided?.decision ? JSON.stringify(origin.decided.decision) : null,
        origin.decided?.choice ?? null,
      )
      if (origin.obj?.comment) {
        const { comment, to } = origin.obj
        if (this.objExternal) {
          if (!to) throw new RelayError("unavailable", "the provider omitted the ask target")
          this.objQueueAsk(comment, id, to)
        } else this.objectives.askSent(comment, { message: id, to })
      }
      if (parent) this.sql.all(`UPDATE deliveries SET acked_at = ? WHERE message_id = ? AND endpoint = ? AND acked_at IS NULL`, now, parent.id, from)
      if (parent && kind === "reply" && parent.thread.startsWith("obj:")) {
        if (this.objExternal) this.objExternal.answered(parent.id, from, body)
        else this.objectives.answered(parent.id, from, body)
      }
      const deliveries: SendResult["deliveries"] = []
      for (const recipient of recipients) {
        const seq = this.insertDelivery(id, recipient.id, expires)
        this.sql.all(`INSERT INTO pair_events (from_ep, to_ep, at) VALUES (?, ?, ?)`, from, recipient.id, now)
        if (treeSends && recipient.kind !== "human") this.sql.all(`INSERT INTO tree_events (tree, at) VALUES (?, ?)`, tree, now)
        const view = this.view(recipient)
        const hibernated = view.presence === "hibernated"
        const queued = view.presence === "offline" || hibernated
        const offline = view.presence === "offline" && now - Math.max(recipient.last_seen ?? 0, recipient.hook_seen ?? 0) >= ASK_ENDED_GRACE_MS
        const declined = this.wakeDeclined(recipient, from)
        const state = this.reach(sender, recipient, offline, declined, now)
        const woken = state === "running" && recipient.status_state === "done"
        const needsHook = state === "running" && !woken && !hasPush(recipient, declined)
        const midTurn = needsHook && activeHookTurn(recipient, now)
        const waiting = needsHook && !midTurn && this.waitShows(recipient, seq, now)
        const wake = state === "ended" && !hibernated ? wakeOf(recipient) : view.wake
        deliveries.push({
          endpoint: recipient.id,
          address: view.address,
          seq,
          offline,
          ...(queued ? { queued } : {}),
          last_seen: view.last_seen,
          ...(state ? { state } : {}),
          ...(needsHook && !midTurn && !waiting ? { reach: "prompt" as const } : {}),
          ...(hibernated && recipient.wake_declined ? { wake: "declined" as const } : wake ? { wake } : {}),
          ...((view.presence === "idle" && !midTurn && !waiting) || woken ? { idle: true as const } : {}),
          ...(hibernated ? { hibernated: true as const } : {}),
          ...(hibernated && recipient.wake_eta ? { wake_eta_s: recipient.wake_eta } : {}),
        })
      }
      for (const { key, address } of pending) {
        const seq = this.insertDelivery(id, key, expires)
        if (treeSends) this.sql.all(`INSERT INTO tree_events (tree, at) VALUES (?, ?)`, tree, now)
        deliveries.push({ endpoint: key, address, seq, offline: false, queued: true, last_seen: null, state: "starting" })
      }
      for (const name of fanOut) this.sql.all(`INSERT INTO tree_events (tree, at) VALUES (?, ?)`, `group:${name}`, now)
      const sent: SendResult = { id, thread, hop, deliveries, ...(warnings.length ? { warnings } : {}) }
      if (clientId) {
        this.sql.all(
          `INSERT OR REPLACE INTO idempotency (from_ep, client_id, payload_hash, result, created_at) VALUES (?, ?, ?, ?, ?)`,
          from,
          clientId,
          payloadHash,
          JSON.stringify(sent),
          now,
        )
      }
      this.audit("send", from, id, { to: deliveries.map((d) => d.address), kind, bytes, hop, thread, data_class: dataClass })
      if (origin.link)
        this.audit("adopt_request", from, id, {
          by: this.address(sender),
          auth: origin.link,
          target: this.address(recipients[0]!),
          parent: this.address(sender),
        })
      for (const recipient of recipients) this.detectPingPong(sender, recipient)
      origin.release?.remember(sent)
      return sent
    })
    return result
  }

  private wakeDeclined(row: EndpointRow, sender: string | undefined): boolean {
    return row.wake_declined !== null && row.declined_from === (sender ?? this.humanId())
  }

  /** A delivery wakes every poll on the endpoint, but only some polls return that delivery. */
  private waitShows(row: EndpointRow, seq: number, now: number): boolean {
    const waits = this.mailWaits?.(row.id)
    if (!waits) return false
    for (const wait of waits) {
      if (wait.kind === "inbox") {
        if (seq > wait.after) return true
      } else if (wait.kind === "reply") {
        if (this.firstReply(row.id, wait.request, now)?.seq === seq) return true
      } else {
        if (!this.holds(row, wait, true)) continue
        if (wait.kind === "stop") {
          if (this.stopShows(row, now, seq)) return true
        } else if (this.injectionPage(row, now, wait.promptOnly, true).shown.some((m) => m.seq === seq)) return true
      }
    }
    return false
  }

  /** a local agent recipient's {@link Reach} for a send from `sender`; none for a human, the relay or another machine's row */
  private reach(sender: EndpointRow, recipient: EndpointRow, offline: boolean, declined: boolean, now: number): Reach | undefined {
    if (recipient.kind !== "agent" || !this.localRow(recipient)) return undefined
    const done = recipient.status_state === "done"
    if ((done || this.presence(recipient, now) === "offline") && this.unjoinedSpawn(sender, recipient.handle, now)) return "starting"
    if (done) return resumes(recipient, declined) || this.rootWake(recipient, now)?.root.wakers ? "running" : "ended"
    return offline ? "offline" : "running"
  }

  /**
   * the newest `swarm spawn` grant `sender` issued for `handle` that no harness has joined with yet, while it may still be: unspent, unrevoked,
   * unexpired and its spawn process not gone
   */
  private unjoinedSpawn(sender: EndpointRow, handle: string, now: number): GrantRow | undefined {
    const grant = one<GrantRow>(
      this.sql,
      `SELECT * FROM grants WHERE issuer = ? AND name = ? AND spawn = 1 AND used_by IS NULL AND revoked_at IS NULL AND expires_at > ? ORDER BY created_at DESC LIMIT 1`,
      sender.id,
      handle,
      now,
    )
    const pid = Number(/^pid:(\d+):/.exec(grant?.bound_process ?? "")?.[1])
    return grant && !(pid && !this.alive(pid)) ? grant : undefined
  }

  /**
   * the `swarm spawn` grant behind a local address no endpoint holds yet, when `sender` issued it and its harness has not joined
   * ({@link unjoinedSpawn}): a send waits there under {@link pendingKey} until the claim that spends it takes it ({@link takePending})
   */
  private unjoinedTarget(sender: EndpointRow, address: unknown, now: number): GrantRow | undefined {
    if (typeof address !== "string") return undefined
    const text = address.trim()
    const slash = text.indexOf("/")
    const handle = text.slice(slash + 1)
    if (
      (slash !== -1 && ![...LOCAL_USERS, this.user].includes(text.slice(0, slash))) ||
      !validHandle(handle) ||
      this.byHandle(handle) ||
      this.aliasTarget(handle)
    )
      return undefined
    return this.unjoinedSpawn(sender, handle, now)
  }

  /**
   * the messages a spawner sent its spawn before it joined pass to the endpoint that spent the grant, each checked against the policy now
   * that the endpoint has a subject: one it refuses is dropped, audited for the spawner
   */
  private takePending(endpoint: string): void {
    for (const grant of this.sql.all<{ token_hash: string; issuer: string }>(
      `SELECT token_hash, issuer FROM grants WHERE used_by = ? AND spawn = 1`,
      endpoint,
    )) {
      const seqs = this.sql
        .all<{ seq: number }>(`UPDATE deliveries SET endpoint = ? WHERE endpoint = ? RETURNING seq`, endpoint, pendingKey(grant.token_hash))
        .map((row) => row.seq)
      const issuer = this.byId(grant.issuer)
      const row = this.byId(endpoint)!
      const refusal = seqs.length && issuer ? policyRefusal(this.policy, this.subject(issuer), this.subject(row), this.policyBound) : null
      if (!refusal) continue
      for (const seq of seqs) this.sql.all(`DELETE FROM deliveries WHERE seq = ?`, seq)
      this.audit("refuse", issuer!.id, null, {
        code: "policy_refused",
        message: `${refusal} (${this.address(row)})`,
        to: [this.address(row)],
        dropped: seqs.length,
      })
    }
  }

  /**
   * the oldest unacked deliveries after the cursor, and those a background hook showed in the last ${LIMITS.deferredShowS} s whose showing has
   * not settled ({@link injected}), with `shown_at`: the harness may hand the agent that hook's text only after this call; reading counts as
   * receiving for the causal hop
   */
  inbox(endpoint: string, options: { after?: number | undefined; limit?: number | undefined } = {}): Envelope[] {
    const now = this.now()
    const limit = Math.min(Math.max(1, Math.floor(options.limit ?? LIMITS.inboxPage)), LIMITS.inboxPage)
    const rows = this.sql.all<MessageRow & { seq: number; deferred_at: number | null; acked_at: number | null }>(
      `SELECT m.*, d.seq AS seq, d.deferred_at AS deferred_at, d.acked_at AS acked_at FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint = ? AND (d.acked_at IS NULL OR d.deferred_at > ?) AND d.expires_at > ? AND d.seq > ?
       ORDER BY d.seq LIMIT ?`,
      endpoint,
      now - LIMITS.deferredShowS * 1000,
      now,
      Math.max(0, Math.floor(options.after ?? 0)),
      limit,
    )
    this.received(endpoint, rows, now)
    return rows.map((row) => {
      const envelope = this.envelope(row, row.seq)
      return row.acked_at !== null && row.deferred_at !== null ? { ...envelope, shown_at: new Date(row.deferred_at).toISOString() } : envelope
    })
  }

  /**
   * the open decisions addressed to `endpoint`, oldest first, after the decision id `after`: stored, unanswered and unexpired, whatever became
   * of their deliveries. Only this machine's human is ever asked one
   */
  decisions(endpoint: string, options: { after?: unknown; limit?: unknown } = {}): { decisions: Envelope[]; next: string | null } {
    if (options.after !== undefined && typeof options.after !== "string") throw new RelayError("invalid_params", "after is a decision's id")
    if (options.limit !== undefined && typeof options.limit !== "number") throw new RelayError("invalid_params", "limit is a number")
    const after = options.after ?? null
    const row = this.mustEndpoint(endpoint)
    if (row.kind !== "human" || !this.localRow(row)) return { decisions: [], next: after }
    const limit = Math.min(Math.max(1, Math.floor(options.limit ?? LIMITS.inboxPage)), LIMITS.inboxPage)
    const rows = this.sql.all<MessageRow>(
      `SELECT * FROM messages WHERE decision IS NOT NULL AND answered_at IS NULL AND expires_at > ? AND id > ?
       AND CASE WHEN json_valid(decision) THEN json_type(decision, '$.title') = 'text' AND json_type(decision, '$.options') = 'array' ELSE 0 END
       ORDER BY id LIMIT ?`,
      this.now(),
      after ?? "",
      limit,
    )
    return { decisions: rows.map((message) => this.envelope(message, undefined, endpoint)), next: rows.at(-1)?.id ?? after }
  }

  /**
   * A channel push's page: the oldest unacked deliveries no hook showed or holds, held from the hooks for ${LIMITS.injectHoldS} s under `hold`
   * until {@link injected} confirms them; reading counts as receiving for the causal hop. With `subagents` (the root's waker asks), also those
   * to its idle in-process subagents, tagged `for` the subagent and without a relation: confirming marks them injected, never read, so they stay
   * in the subagent's inbox while no hook of it shows them again
   */
  offer(endpoint: string, options: { limit?: number; subagents?: boolean; holdS?: number } = {}): { messages: Envelope[]; hold: string | null } {
    const now = this.now()
    const limit = Math.min(Math.max(1, Math.floor(options.limit ?? LIMITS.inboxPage)), LIMITS.inboxPage)
    const subagents = options.subagents ? this.idleSubagents(endpoint, now) : new Map<string, NonNullable<Envelope["for"]>>()
    const ids = [endpoint, ...subagents.keys()]
    const rows = this.sql.all<MessageRow & { seq: number; delivered_to: string }>(
      `SELECT m.*, d.seq AS seq, d.endpoint AS delivered_to FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint IN (SELECT value FROM json_each(?)) AND d.acked_at IS NULL AND d.expires_at > ? AND d.injected_at IS NULL
       AND (d.offered_until IS NULL OR d.offered_until <= ?)
       ORDER BY d.seq LIMIT ?`,
      JSON.stringify(ids),
      now,
      now,
      limit,
    )
    const hold = this.hold(
      rows.map((row) => row.seq),
      now,
      options.holdS,
    )
    this.received(endpoint, rows, now)
    for (const id of subagents.keys())
      this.received(
        id,
        rows.filter((row) => row.delivered_to === id),
        now,
      )
    const messages = rows.map((row) => {
      const envelope = this.envelope(row, row.seq)
      const tag = subagents.get(row.delivered_to)
      if (!tag) return envelope
      const { relation: _relation, parent_key: _key, ...rest } = envelope
      return { ...rest, for: tag }
    })
    return { messages, hold }
  }

  /** the root's idle (`done`) in-process subagents its waker is offered messages for ({@link rootWake}), with their tags */
  private idleSubagents(root: string, now: number): Map<string, NonNullable<Envelope["for"]>> {
    const tags = new Map<string, NonNullable<Envelope["for"]>>()
    for (const row of this.sql.all<EndpointRow>(
      `SELECT * FROM endpoints WHERE parent_ep = ? AND kind = 'agent' AND status_state = 'done' AND substr(session, 1, 4) = 'sub:'`,
      root,
    )) {
      const wake = this.rootWake(row, now)
      if (wake) tags.set(row.id, { address: this.address(row), subagent: wake.id })
    }
    return tags
  }

  /**
   * The unread deliveries no hook has shown the agent yet, oldest first: up to ${LIMITS.injectMessages} whose wrapped text fits in
   * ${LIMITS.injectBytes} bytes, the rest counted in `more` and left for a later hook, and one too big for any hook counted once. `offered` holds
   * their seqs, held from other hooks for ${LIMITS.injectHoldS} s under `hold`: the hook confirms them with {@link injected} once it printed them,
   * else they are offered again. A stop with `pushNow` includes a ready push unless held. A count reports what is unread and, in `awaiting`, the
   * require_reply requests it has not replied to, read or not; a `count` also says in `waiting` how many unread no hook has shown or holds, so a
   * hook recounts its `more` after another hook's offer. A stop is `forced` while `awaiting` (or, with `holdUnread`, the unread count) is
   * above zero and fewer than ${LIMITS.stopBlocks} printed holds ({@link stopHeld}) since the session started; it also lists in `nudge` the other
   * requests it has not replied to and no hook nudged about ({@link nudged}), up to ${LIMITS.injectMessages}, the rest counted in `nudge_more`.
   * `block` says whether to keep the agent from stopping: forced, or with a nudge. A stop also counts its live spawned `workers` and the
   * `worker_unread` messages {@link stopWait} would show, and with either, the `pushes_left` of the prompt's, the `prompts` mark its wait
   * passes on and `wakeable` when a message wakes the endpoint anyway ({@link wakes}), so the stop need not wait. A stop that asks for `directives` is also held, fewer than ${LIMITS.directiveHolds} times a session ({@link restated}), for its
   * parent's messages the agent may not have seen ({@link lateDirectives}): shown and offered within ${LIMITS.pushBytes} bytes, all their seqs in
   * `directive_seqs`. Any call says `brief` once the session was shown the full preamble ({@link briefed}), and one that is no stop names in
   * `intro` the spawner of an endpoint a `swarm spawn` grant placed, with the grant's steer key in `intro_key`, until a hook showed it
   * ({@link introduced}). A hook of another process than the one holding the endpoint (a child that inherited the session key) gets nothing.
   * A wake or a prompt with `promptOnly` also offers live workers' messages. The latter uses `LIMITS.pushBytes`.
   */
  inject(
    endpoint: string,
    options: {
      stop?: boolean
      count?: boolean
      holdUnread?: boolean
      directives?: boolean
      transient?: boolean
      process?: string
      wake?: boolean
      pushNow?: boolean
      promptOnly?: boolean
    } = {},
  ): {
    messages: Envelope[]
    offered: number[]
    hold: string | null
    more: number
    unread: number
    waiting?: number
    block: boolean
    forced?: boolean
    awaiting?: number
    nudge?: StopNudge[]
    nudge_more?: number
    workers?: number
    worker_unread?: number
    pushes_left?: number
    prompts?: number
    wakeable?: true
    brief?: true
    intro?: string
    intro_key?: string
    directives?: Envelope[]
    directive_seqs?: number[]
  } {
    const now = this.now()
    const me = this.mustEndpoint(endpoint)
    if (!this.holds(me, options)) return { messages: [], offered: [], hold: null, more: 0, unread: 0, block: false }
    const brief = me.briefed ? { brief: true as const } : {}
    const spawner = options.stop === true || me.introduced ? undefined : this.spawnerOf(me, now)
    const intro = spawner ? { intro: this.address(spawner.row), ...(spawner.steer ? { intro_key: spawner.steer } : {}) } : {}
    const live = `d.endpoint = ? AND d.acked_at IS NULL AND d.expires_at > ?`
    const fresh = `${live} AND d.injected_at IS NULL AND (d.offered_until IS NULL OR d.offered_until <= ?)`
    const unread = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM deliveries d WHERE ${live}`, endpoint, now)!.n
    if (options.stop === true || options.count === true) {
      const awaiting = one<{ n: number }>(
        this.sql,
        `SELECT COUNT(*) AS n FROM deliveries d JOIN messages m ON m.id = d.message_id
         WHERE d.endpoint = ? AND d.expires_at > ? AND m.require_reply = 1
         AND NOT EXISTS (SELECT 1 FROM messages r WHERE r.reply_to = m.id AND r.from_ep = d.endpoint AND r.kind = 'reply')`,
        endpoint,
        now,
      )!.n
      if (options.stop !== true) {
        const waiting = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM deliveries d WHERE ${fresh}`, endpoint, now, now)!.n
        return { messages: [], offered: [], hold: null, more: 0, unread, waiting, block: false, ...(awaiting ? { awaiting } : {}), ...brief, ...intro }
      }
      const forced = (awaiting > 0 || (options.holdUnread === true && unread > 0)) && (me.stop_blocks ?? 0) < LIMITS.stopBlocks
      const asked = `FROM deliveries d JOIN messages m ON m.id = d.message_id
         WHERE d.endpoint = ? AND d.expires_at > ? AND d.nudged_at IS NULL AND m.kind = 'request' AND COALESCE(m.require_reply, 0) <> 1
         AND NOT EXISTS (SELECT 1 FROM messages r WHERE r.reply_to = m.id AND r.from_ep = d.endpoint AND r.kind = 'reply')`
      const total = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n ${asked}`, endpoint, now)!.n
      const nudge = this.sql
        .all<{ seq: number; id: string; from_ep: string; acked_at: number | null }>(
          `SELECT d.seq, m.id, m.from_ep, d.acked_at ${asked} ORDER BY d.seq LIMIT ?`,
          endpoint,
          now,
          LIMITS.injectMessages,
        )
        .map((row) => ({ seq: row.seq, from: this.addressOf(row.from_ep), id: row.id, unread: row.acked_at === null }))
      const { workers, starting } = this.liveWorkers(me, now)
      const fromWorkers = this.workerUnread(me, now, true)
      const late = options.directives === true && (me.directive_holds ?? 0) < LIMITS.directiveHolds ? this.lateDirectives(me, now, options.promptOnly) : []
      const block = forced || nudge.length > 0 || late.length > 0
      const push = options.pushNow && !block && fromWorkers ? this.stopWait(endpoint, options) : undefined
      if (options.transient && (block || push?.messages.length)) this.sql.all(`UPDATE endpoints SET hook_turn = ? WHERE id = ?`, now, endpoint)
      const { shown, offered } = this.budget(late, LIMITS.pushBytes)
      const hold = this.hold(offered, now)
      this.received(endpoint, shown, now)
      return {
        messages: push?.messages ?? [],
        offered: push?.offered ?? offered,
        hold: push?.hold ?? hold,
        more: push?.offered.length ? push.more + push.others : 0,
        unread,
        block,
        forced,
        ...(awaiting ? { awaiting } : {}),
        ...(nudge.length ? { nudge } : {}),
        ...(total > nudge.length ? { nudge_more: total - nudge.length } : {}),
        ...(workers.length + starting ? { workers: workers.length + starting } : {}),
        ...(fromWorkers ? { worker_unread: fromWorkers } : {}),
        ...(workers.length + starting + fromWorkers
          ? { pushes_left: this.pushesLeft(me), prompts: me.prompts ?? 0, ...(wakes(me) ? { wakeable: true as const } : {}) }
          : {}),
        ...(late.length ? { directives: shown.map((row) => this.envelope(row, row.seq)), directive_seqs: late.map((row) => row.seq) } : {}),
        ...brief,
      }
    }
    const waiting = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM deliveries d WHERE ${fresh}`, endpoint, now, now)!.n
    const { shown, offered } = this.injectionPage(me, now, options.promptOnly, options.wake)
    const hold = this.hold(offered, now)
    this.received(endpoint, shown, now)
    return { messages: shown.map((row) => this.envelope(row, row.seq)), offered, hold, more: waiting - shown.length, unread, block: false, ...brief, ...intro }
  }

  private injectionPage(me: EndpointRow, now: number, promptOnly = false, wake = false) {
    const rows = this.sql.all<MessageRow & { seq: number }>(
      `SELECT m.*, d.seq AS seq FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint = ? AND d.acked_at IS NULL AND d.expires_at > ? AND d.injected_at IS NULL AND (d.offered_until IS NULL OR d.offered_until <= ?)
       ORDER BY d.seq LIMIT ?`,
      me.id,
      now,
      now,
      LIMITS.inboxPage,
    )
    return this.budget(rows, promptOnly ? LIMITS.pushBytes : LIMITS.injectBytes, wake || promptOnly ? undefined : () => this.pushable(me, now))
  }

  /**
   * the parent's messages to `me` a stop restates, oldest first: not restated yet and either unread or injected at or after its last tool
   * event, whose hook context may never reach the model before it ends; one injected before a later tool event was seen
   */
  private lateDirectives(me: EndpointRow, now: number, promptOnly = false): (MessageRow & { seq: number })[] {
    const tool =
      one<{ at: number | null }>(this.sql, `SELECT MAX(at) AS at FROM activity WHERE endpoint = ? AND kind = 'tool' AND agent IS NULL`, me.id)!.at ?? 0
    const steered = this.steerIssuers(me)
    const senders = steered.length
      ? steered
      : [
          ...new Set([
            ...this.ancestorsOf(me),
            ...this.sql.all<{ issuer: string }>(`SELECT issuer FROM grants WHERE used_by = ? AND revoked_at IS NULL`, me.id).map((row) => row.issuer),
          ]),
        ]
    if (!senders.length) return []
    const rows = this.sql.all<MessageRow & { seq: number }>(
      `SELECT m.*, d.seq AS seq FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint = ? AND d.expires_at > ? AND d.restated_at IS NULL AND (d.acked_at IS NULL OR d.injected_at >= ?)
       AND m.from_ep IN (SELECT value FROM json_each(?)) AND m.via IS NULL ORDER BY d.seq LIMIT ?`,
      me.id,
      now,
      promptOnly ? null : tool,
      JSON.stringify(senders),
      LIMITS.inboxPage,
    )
    return rows.filter((row) => this.kinship(this.byId(row.from_ep), me, row.created_at).relation === "parent")
  }

  /** the agent whose unrevoked `swarm spawn` grant `me` spent, while it stands to `me` as its parent, and that grant's steer key */
  private spawnerOf(me: EndpointRow, now: number): { row: EndpointRow; steer: string | null } | undefined {
    const grant = one<{ issuer: string; steer: string | null }>(
      this.sql,
      `SELECT issuer, steer FROM grants WHERE used_by = ? AND spawn = 1 AND revoked_at IS NULL ORDER BY created_at DESC LIMIT 1`,
      me.id,
    )
    const issuer = grant ? this.byId(grant.issuer) : undefined
    return issuer && this.kinOf(issuer, me, now) === "parent" ? { row: issuer, steer: grant!.steer } : undefined
  }

  /**
   * up to ${LIMITS.injectMessages} rows, oldest first, whose wrapped text fits in `bytes`; `offered` adds each one too big for this hook, shown
   * never, except one among `pushable` that fits a stop's push, left unoffered for {@link stopWait} to show whole
   */
  private budget(
    rows: (MessageRow & { seq: number })[],
    bytes: number,
    pushable?: () => Set<number>,
  ): { shown: (MessageRow & { seq: number })[]; offered: number[]; used: number } {
    const shown: (MessageRow & { seq: number })[] = []
    const offered: number[] = []
    let used = 0
    let push: Set<number> | undefined
    for (const row of rows) {
      const size = utf8Bytes(wrapMessage(this.envelope(row, row.seq)))
      if (size > bytes) {
        if (pushable && size <= LIMITS.pushBytes) {
          push ??= pushable()
          if (push.has(row.seq)) continue
        }
        offered.push(row.seq)
        continue
      }
      if (shown.length >= LIMITS.injectMessages || used + size > bytes) break
      shown.push(row)
      offered.push(row.seq)
      used += size
    }
    return { shown, offered, used }
  }

  /**
   * A stop that waits on spawned workers: their unread messages no hook has shown or holds, and the relay's handbacks about them (a `worker `
   * notice from the relay), held like {@link inject}'s within ${LIMITS.pushBytes} bytes of wrapped text, the rest counted in `more`; the live
   * workers ({@link liveWorkers}) by address and those not joined yet in `starting`. With a worker's message to show, the other unread
   * messages no hook has shown or holds follow theirs ({@link pushOthers}), `others_shown` of them, held with them; `others` counts the other
   * unread ones left. A live worker's messages wait ${LIMITS.pushGapS} s after a push showed one of its own ({@link pushed}), and with no
   * push left since the last prompt nothing is shown. `prompted` says a prompt came since inject handed out the `prompts` mark, `wakeable` that
   * a message wakes the endpoint anyway ({@link wakes}), which ends a wait. A hook of
   * another process than the one holding the endpoint gets nothing. `peek`: the same answer, nothing held (`hold` null) or marked received.
   */
  stopWait(endpoint: string, options: { transient?: boolean; process?: string; prompts?: number; peek?: boolean } = {}): StopWaitResult {
    const now = this.now()
    const me = this.mustEndpoint(endpoint)
    if (!this.holds(me, options)) return { messages: [], offered: [], hold: null, more: 0, workers: [], starting: 0, others: 0, pushes_left: 0 }
    const { workers, starting, paced } = this.liveWorkers(me, now)
    const live = this.liveWorkers(me, now, "background")
    const background = [...live.workers.map((row) => this.address(row)), ...live.unjoined.filter(Boolean).map((name) => `${this.user}/${name}`)]
    const { left, waiting, shown, offered, others } = this.pushPage(me, now, paced)
    const unread = one<{ n: number }>(
      this.sql,
      `SELECT COUNT(*) AS n FROM deliveries d WHERE d.endpoint = ? AND d.acked_at IS NULL AND d.expires_at > ?`,
      me.id,
      now,
    )!.n
    const hold = options.peek ? null : this.hold([...offered, ...others.map((row) => row.seq)], now)
    if (!options.peek) this.received(endpoint, [...shown, ...others], now)
    return {
      messages: [...shown, ...others].map((row) => this.envelope(row, row.seq)),
      offered: [...offered, ...others.map((row) => row.seq)],
      hold,
      more: waiting - shown.length,
      workers: workers.map((row) => this.address(row)),
      starting,
      ...(background.length ? { background } : {}),
      others: unread - this.workerUnread(me, now, false) - others.length,
      ...(others.length ? { others_shown: others.length } : {}),
      pushes_left: left,
      ...(options.prompts !== undefined && options.prompts !== (me.prompts ?? 0) ? { prompted: true as const } : {}),
      ...(wakes(me) ? { wakeable: true as const } : {}),
      ...(me.briefed ? { brief: true as const } : {}),
    }
  }

  private pushRows(where: string, params: SqlValue[]) {
    return this.sql.all<MessageRow & { seq: number }>(`SELECT m.*, d.seq AS seq ${where} ORDER BY d.seq LIMIT ?`, ...params, LIMITS.inboxPage)
  }

  private stopShows(me: EndpointRow, now: number, seq?: number): boolean {
    if (!this.pushesLeft(me)) return false
    const { workers, starting, paced } = this.liveWorkers(me, now, "preview")
    const live = workers.length > 0 || starting > 0
    if (seq === undefined && live) return true
    const page = this.workerMessages(me, now, true, paced)
    if (seq === undefined) return !!one(this.sql, `SELECT 1 ${page.where} LIMIT 1`, ...page.params)
    const rows = this.pushRows(page.where, page.params)
    if (!rows.length && !live) return false
    const { shown, used } = this.budget(rows, LIMITS.pushBytes)
    if (shown.some((row) => row.seq === seq)) return true

    // Other mail is newest first and excludes even paced workers.
    const { where, params } = paced.length ? this.workerMessages(me, now, true) : page
    const other = one<MessageRow>(
      this.sql,
      `SELECT msg.* FROM deliveries sent JOIN messages msg ON msg.id = sent.message_id
       WHERE sent.seq = ? AND NOT EXISTS (SELECT 1 ${where} AND d.seq = sent.seq)`,
      seq,
      ...params,
    )
    return !!other && utf8Bytes(wrapMessage(this.envelope(other, seq))) <= LIMITS.pushBytes - used
  }

  private pushPage(me: EndpointRow, now: number, paced: string[]) {
    const left = this.pushesLeft(me)
    const { where, params } = this.workerMessages(me, now, true, paced)
    const rows = left ? this.pushRows(where, params) : []
    const waiting = left ? one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n ${where}`, ...params)!.n : 0
    const { shown, offered, used } = this.budget(rows, LIMITS.pushBytes)
    const others = rows.length ? this.pushOthers(me, now, LIMITS.pushBytes - used) : []
    return { left, waiting, shown, offered, others }
  }

  /**
   * the unread messages no hook has shown or holds that a push shows after its workers' ({@link pushable}): newest first, up to
   * ${LIMITS.injectMessages} whose wrapped text fits whole in `bytes`, in seq order
   */
  private pushOthers(me: EndpointRow, now: number, bytes: number): (MessageRow & { seq: number })[] {
    const workers = this.pushable(me, now)
    const rows = this.sql.all<MessageRow & { seq: number }>(
      `SELECT m.*, d.seq AS seq FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint = ? AND d.acked_at IS NULL AND d.expires_at > ? AND d.injected_at IS NULL AND (d.offered_until IS NULL OR d.offered_until <= ?)
       ORDER BY d.seq DESC LIMIT ?`,
      me.id,
      now,
      now,
      LIMITS.inboxPage,
    )
    const picked: (MessageRow & { seq: number })[] = []
    let left = bytes
    for (const row of rows) {
      if (picked.length >= LIMITS.injectMessages) break
      if (workers.has(row.seq)) continue
      const size = utf8Bytes(wrapMessage(this.envelope(row, row.seq)))
      if (size > left) continue
      picked.push(row)
      left -= size
    }
    return picked.reverse()
  }

  private pushesLeft(me: EndpointRow): number {
    return Math.max(0, LIMITS.pushes - (me.pushes ?? 0))
  }

  /**
   * a hook printed a push that continued the stop: it counts toward the ${LIMITS.pushes} since the last prompt, and the workers whose messages
   * among `read` it showed wait ${LIMITS.pushGapS} s before their next one does; whether it was counted
   */
  pushed(endpoint: string, read: unknown, options: { transient?: boolean; process?: string } = {}): boolean {
    const me = this.mustEndpoint(endpoint)
    if (!this.holds(me, options)) return false
    const now = this.now()
    const counted =
      this.sql.all(
        `UPDATE endpoints SET pushes = COALESCE(pushes, 0) + 1, hook_turn = COALESCE(?, hook_turn) WHERE id = ? AND COALESCE(pushes, 0) < ? RETURNING id`,
        options.transient ? now : null,
        endpoint,
        LIMITS.pushes,
      ).length > 0
    for (const seq of seqList(read)) {
      this.sql.all(
        `UPDATE grants SET pushed_at = ? WHERE issuer = ? AND spawn = 1 AND used_by = (SELECT m.from_ep FROM deliveries d JOIN messages m ON m.id = d.message_id WHERE d.seq = ? AND d.endpoint = ?)`,
        now,
        me.id,
        seq,
        endpoint,
      )
    }
    return counted
  }

  private bindReports(row: EndpointRow, process: string | null, session: string | null, thread: string | null, reset: boolean, from?: EndpointRow): void {
    const key = reportKey(process, session)
    const carry = from?.hook_reported && from.report_key === key && !staleReports(from) ? from : undefined
    const changed = reset || staleReports(row)
    const current = changed ? null : row.report_session
    const next = reportThread(changed ? undefined : row, carry, thread)
    if (changed || (current && current !== next)) this.sql.all(`UPDATE endpoints SET ${RESET_REPORTS} WHERE id = ?`, row.id)
    if (carry || current !== next || (!changed && row.report_key && row.report_key !== key))
      this.sql.all(
        "UPDATE endpoints SET hook_reported = MAX(hook_reported, ?), report_key = ?, report_session = ? WHERE id = ?",
        carry ? 1 : 0,
        key,
        next,
        row.id,
      )
  }

  /** A socket keeps this generation so a late frame cannot report for the next owner of the row. */
  reportEpoch(endpoint: string, claim: { process?: unknown; session?: unknown } = {}, admitted?: string | null, transient = false): number | null {
    const row = this.mustEndpoint(endpoint)
    const process = admitted ?? claim.process
    const session = claim.session && claim.session === claim.process ? process : claim.session
    if (!transient && process && row.process !== process) return null
    const current = row.session ?? row.session_key
    if (session && current !== session) {
      const derived = transient && session === process && current === row.process
      if (!derived || !current || typeof session !== "string" || !sameHarness(current, session)) return null
    }
    return row.report_epoch
  }

  firstToolCall(endpoint: string, epoch?: number | null, harnessSession?: string, params: object = {}): Pick<EndpointView, "hook_note"> {
    const row = this.mustEndpoint(endpoint)
    if (!localAgent(row) || !row.connections || !row.token_hash || subSession(row) || (epoch !== undefined && epoch !== row.report_epoch) || staleReports(row))
      throw new RelayError("unauthorized", "only the current agent session reports its tool calls")
    if (Object.keys(params).length) throw new RelayError("invalid_params", "first_tool_call takes no parameters")
    if (bareBinding(row)) return {}
    if (!row.tool_reported) {
      row.report_key = reportKey(row.process, row.session ?? row.session_key)
      this.sql.all(
        "UPDATE endpoints SET tool_reported = 1, report_key = ?, report_session = COALESCE(report_session, ?) WHERE id = ?",
        row.report_key,
        row.hook_reported ? null : (harnessSession ?? null),
        endpoint,
      )
      row.tool_reported = 1
    }
    return missingHook(row) ? { hook_note: "no_hook_reported" } : {}
  }

  private reportHook(row: EndpointRow, options: HookReport, session: string | null, end = false): void {
    if (!options.transient || !localAgent(row) || subSession(row)) return
    if (options.reportEpoch !== undefined && options.reportEpoch !== row.report_epoch) return
    if (bareBinding(row) || staleReports(row)) return
    if (row.process === null ? options.process !== undefined : !options.process || !sameHarness(row.process, options.process)) return
    if (session && (!HARNESS_SESSION.test(session) || (options.harnessSession && session !== options.harnessSession))) return
    const thread = session ?? options.harnessSession ?? null
    if (row.hook_reported && thread && row.report_session && thread !== row.report_session) return
    if (end) this.sql.all(`UPDATE endpoints SET ${RESET_REPORTS} WHERE id = ?`, row.id)
    else if (!row.hook_reported || (thread && !row.report_session))
      this.sql.all(
        "UPDATE endpoints SET hook_reported = 1, report_key = ?, report_session = ? WHERE id = ?",
        reportKey(row.process, row.session ?? row.session_key),
        thread,
        row.id,
      )
  }

  /** a hook saw the user submit a prompt: the push budget starts over and a stop waiting on workers ends; whether it counted */
  prompted(endpoint: string, options: HookReport & { sessionId?: string; steerSession?: string } = {}): boolean {
    const me = this.mustEndpoint(endpoint)
    if (!this.holds(me, options)) return false
    this.reportHook(me, options, options.sessionId ?? options.steerSession ?? null)
    this.finishStop(me, options.steerSession ? { kind: "steer", session: options.steerSession } : undefined)
    this.sql.all(
      `UPDATE endpoints SET prompts = COALESCE(prompts, 0) + 1, pushes = 0, hook_owned = COALESCE(?, hook_owned) WHERE id = ?`,
      options.transient ? this.now() : null,
      endpoint,
    )
    this.turnRuns(endpoint, options.transient ? this.now() : null)
    this.settle(endpoint)
    return true
  }

  /** a turn of the session runs, so its hooks deliver: a broker wake clears until its stop sets it again */
  private turnRuns(endpoint: string, hook: number | null): void {
    this.sql.all(
      `UPDATE endpoints SET hook_turn = COALESCE(?, hook_turn), wake = CASE WHEN hibernate IS NULL AND ${BROKER_WAKE_SQL} THEN NULL ELSE wake END WHERE id = ?`,
      hook,
      endpoint,
    )
  }

  /** whether a prompt should remind the agent to refresh its status note: `every` prompts passed since the note or the last reminder; counts the reminder */
  tldrDue(endpoint: string, every: number): boolean {
    if (!Number.isInteger(every) || every <= 0) return false
    const row = this.mustEndpoint(endpoint)
    const turn = row.prompts ?? 0
    if (row.kind !== "agent" || turn - (row.tldr_turn ?? 0) < every) return false
    this.sql.all(`UPDATE endpoints SET tldr_turn = ? WHERE id = ?`, turn, endpoint)
    return true
  }

  /** the background hooks' showings ({@link injected}) older than ${LIMITS.deferredSettleMs} ms reached the agent: inbox no longer lists them */
  private settle(endpoint: string): void {
    this.sql.all(
      `UPDATE deliveries SET deferred_at = NULL WHERE endpoint = ? AND deferred_at IS NOT NULL AND deferred_at <= ?`,
      endpoint,
      this.now() - LIMITS.deferredSettleMs,
    )
  }

  /**
   * The endpoint's live spawned workers: its unrevoked spawn grants (minted by `swarm spawn` without --no-push, never by spawn-env) from its
   * current spawn that are either unspent and unexpired while their `swarm spawn` process runs (`starting`: the harness has not joined yet),
   * or spent by an endpoint whose status is not done and that is either not offline (by its hooks alone only while its harness process runs)
   * or kept by its `swarm spawn` process, which still runs without having handed back (as while it resumes a codex exec worker); `paced`
   * those a push showed a message from in the last ${LIMITS.pushGapS} s. A process runs while its pid does and, where its start time reads,
   * it started when its key says ({@link running}). spawn_exit marks a spender done and revokes an unspent grant, so a worker goes when its
   * harness exits, else when its presence lapses or its grant expires; an unspent grant whose `swarm spawn` pid is gone (killed before it
   * could report the exit) is revoked here except during a send preview.
   */
  private liveWorkers(me: EndpointRow, now: number, mode: "foreground" | "background" | "preview" = "foreground") {
    const noPush = mode === "background"
    const grants = this.sql.all<Pick<GrantRow, "token_hash" | "used_by" | "bound_process" | "pushed_at" | "handback" | "name">>(
      `SELECT token_hash, used_by, bound_process, pushed_at, handback, name FROM grants WHERE issuer = ? AND spawn = 1 AND no_push IS ${noPush ? "NOT NULL" : "NULL"} AND revoked_at IS NULL AND created_at >= ? AND (used_by IS NOT NULL OR expires_at > ?) ORDER BY created_at`,
      me.id,
      me.spawned_at ?? 0,
      now,
    )
    const workers = new Map<string, EndpointRow>()
    const paced = new Set<string>()
    const unjoined: string[] = []
    for (const grant of grants) {
      const pid = Number(/^pid:(\d+):/.exec(grant.bound_process ?? "")?.[1])
      if (grant.used_by === null) {
        if (pid && !this.alive(pid)) {
          if (mode === "preview") continue
          this.sql.all(`UPDATE grants SET revoked_at = ? WHERE token_hash = ? AND revoked_at IS NULL AND used_by IS NULL`, now, grant.token_hash)
        } else if (!pid || this.running(grant.bound_process!)) unjoined.push(grant.name ?? "")
        continue
      }
      const row = this.byId(grant.used_by)
      if (!row || row.status_state === "done") continue
      const harness = this.presence(row, now) !== "offline" && !(row.connections === 0 && row.process && this.localRow(row) && !this.running(row.process))
      if (!harness && (grant.handback !== null || !pid || !this.running(grant.bound_process!))) continue
      workers.set(row.id, row)
      if (grant.pushed_at !== null && grant.pushed_at > now - LIMITS.pushGapS * 1000) paced.add(row.id)
    }
    return { workers: [...workers.values()], starting: unjoined.length, paced: [...paced], unjoined }
  }

  /** whether the process of a harness-instance key runs: its pid does and, for a full key whose start time reads, it started then */
  private running(key: string): boolean {
    const match = /^pid:(\d+)(?::([A-Za-z0-9:-]+))?$/.exec(key)
    const pid = Number(match?.[1])
    if (!pid) return true
    if (!this.alive(pid)) return false
    const suffix = match![2]
    if (suffix === undefined) return true
    const canonicalStart = canonicalPid(key) !== undefined
    if (!canonicalStart) {
      const started = this.startOf?.(pid, suffix)
      if (started === undefined || started === suffix) return true
      if (!this.observeProcess || !processPid(key)) return false
    }
    const observed = this.observeProcess?.(pid, "liveness")
    return observed ? !!canonical(key, null, observed) : canonicalStart || observed === null
  }

  /**
   * the unread deliveries to `me` from the endpoints that spent its spawn grants (while each held that grant) and the relay's `worker ` handbacks,
   * none of a no_push grant's; `fresh`: only those no hook has shown or holds; none from the `paced` endpoints
   */
  private workerMessages(me: EndpointRow, now: number, fresh: boolean, paced: string[] = []): { where: string; params: SqlValue[] } {
    const system = this.byHandle(SYSTEM_HANDLE)!.id
    return {
      where: `FROM deliveries d JOIN messages m ON m.id = d.message_id
        WHERE d.endpoint = ? AND d.acked_at IS NULL AND d.expires_at > ?
        ${fresh ? "AND d.injected_at IS NULL AND (d.offered_until IS NULL OR d.offered_until <= ?)" : ""}
        ${paced.length ? `AND m.from_ep NOT IN (SELECT value FROM json_each(?))` : ""}
        AND (EXISTS (SELECT 1 FROM grants g WHERE g.issuer = d.endpoint AND g.spawn = 1 AND g.no_push IS NULL AND g.used_by = m.from_ep AND g.created_at >= ?
          AND m.created_at >= g.created_at AND (g.revoked_at IS NULL OR m.created_at <= g.revoked_at))
          OR (m.from_ep = ? AND m.kind = 'message' AND m.body LIKE 'worker %' AND NOT EXISTS (SELECT 1 FROM grants g WHERE g.handback = m.id AND g.no_push = 1)))`,
      params: [me.id, now, ...(fresh ? [now] : []), ...(paced.length ? [JSON.stringify(paced)] : []), me.spawned_at ?? 0, system],
    }
  }

  /** the seqs of the worker messages a stop's push would show ({@link workerMessages}, fresh) */
  private pushable(me: EndpointRow, now: number): Set<number> {
    const { where, params } = this.workerMessages(me, now, true)
    return new Set(this.sql.all<{ seq: number }>(`SELECT d.seq AS seq ${where}`, ...params).map((row) => row.seq))
  }

  private workerUnread(me: EndpointRow, now: number, fresh: boolean): number {
    const { where, params } = this.workerMessages(me, now, fresh)
    return one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n ${where}`, ...params)!.n
  }

  /** A printed denial has no delivery receipt until the harness reports its continuation. */
  pendingStop(endpoint: string, value: unknown, options: { transient?: boolean; process?: string } = {}): void {
    const me = this.mustEndpoint(endpoint)
    if (!this.holds(me, options)) return
    const p = value as PendingStop
    if (
      !p ||
      typeof p.session_id !== "string" ||
      !HARNESS_SESSION.test(p.session_id) ||
      !(p.hold === null || typeof p.hold === "string") ||
      (p.push !== undefined && typeof p.push !== "boolean") ||
      (p.preamble !== undefined && typeof p.preamble !== "boolean")
    )
      throw new RelayError("invalid_params", "invalid pending stop")
    const pending: PendingStop = {
      session_id: p.session_id,
      hold: p.hold,
      seqs: seqList(p.seqs),
      ...(p.read !== undefined ? { read: seqList(p.read) } : {}),
      ...(p.nudged !== undefined ? { nudged: seqList(p.nudged) } : {}),
      ...(p.restated !== undefined ? { restated: seqList(p.restated) } : {}),
      ...(p.push === true ? { push: true } : {}),
      ...(p.preamble === true ? { preamble: true } : {}),
    }
    this.finishStop(me)
    this.sql.all(`UPDATE endpoints SET pending_stop = ? WHERE id = ?`, JSON.stringify(pending), endpoint)
  }

  private finishStop(me: EndpointRow, signal?: { kind: "stop" | "session_end" | "steer"; session: string }): void {
    if (!me.pending_stop) return
    const pending = JSON.parse(me.pending_stop) as PendingStop
    const same = signal?.session === pending.session_id
    if (signal && signal.kind !== "steer" && !same) return
    const { seqs, hold, read, restated, nudged, push, preamble } = pending
    if (!same || signal?.kind === "session_end") {
      if (hold) this.sql.all(`UPDATE deliveries SET offered_hold = NULL, offered_until = NULL WHERE endpoint = ? AND offered_hold = ?`, me.id, hold)
    } else {
      const current = new Set(
        this.sql.all<{ seq: number }>(`SELECT seq FROM deliveries WHERE endpoint = ? AND offered_hold = ?`, me.id, hold).map((row) => row.seq),
      )
      const held = (seq: number) => current.has(seq)
      const offered = seqs.filter(held)
      this.injected(offered, hold, { endpoint: me.id, read })
      if (restated) this.restated(me.id, restated.filter(held), undefined)
      if (nudged) this.nudged(me.id, nudged)
      if (push && offered.length) this.pushed(me.id, (read ?? []).filter(held))
      if (preamble && offered.length) this.briefed(me.id)
    }
    this.sql.all(`UPDATE endpoints SET pending_stop = NULL WHERE id = ?`, me.id)
  }

  /** a hook printed a held stop: it counts toward the session's ${LIMITS.stopBlocks}; whether it was counted */
  stopHeld(endpoint: string, options: { transient?: boolean; process?: string } = {}): boolean {
    if (!this.holds(this.mustEndpoint(endpoint), options)) return false
    return (
      this.sql.all(
        `UPDATE endpoints SET stop_blocks = COALESCE(stop_blocks, 0) + 1 WHERE id = ? AND COALESCE(stop_blocks, 0) < ? RETURNING id`,
        endpoint,
        LIMITS.stopBlocks,
      ).length > 0
    )
  }

  /**
   * a hook printed a stop that restated these late parent directives, in full or as a pointer: none is restated again, those among `read`
   * are acked, and the hold counts toward the session's ${LIMITS.directiveHolds}; how many it marked
   */
  restated(endpoint: string, seqs: unknown, read: unknown, options: { transient?: boolean; process?: string } = {}): number {
    const list = seqList(seqs)
    if (!this.holds(this.mustEndpoint(endpoint), options)) return 0
    const now = this.now()
    const acks = new Set(read === undefined ? [] : seqList(read))
    let marked = 0
    let acked = 0
    for (const seq of list) {
      const hit = this.sql.all(
        `UPDATE deliveries SET restated_at = ? WHERE seq = ? AND endpoint = ? AND restated_at IS NULL RETURNING seq`,
        now,
        seq,
        endpoint,
      ).length
      marked += hit
      if (hit && acks.has(seq)) acked += this.sql.all(`UPDATE deliveries SET acked_at = ? WHERE seq = ? AND acked_at IS NULL RETURNING seq`, now, seq).length
    }
    if (acked) this.audit("ack", endpoint, null, { count: acked, via: "inject" })
    if (marked) this.sql.all(`UPDATE endpoints SET directive_holds = COALESCE(directive_holds, 0) + 1 WHERE id = ?`, endpoint)
    return marked
  }

  /** a hook printed the full preamble: the session's later hooks print the brief marker; whether it counted */
  briefed(endpoint: string, options: { transient?: boolean; process?: string } = {}): boolean {
    if (!this.holds(this.mustEndpoint(endpoint), options)) return false
    this.sql.all(`UPDATE endpoints SET briefed = 1 WHERE id = ?`, endpoint)
    return true
  }

  /** a hook printed who spawned the endpoint: inject stops naming it until the session starts again; whether it counted */
  introduced(endpoint: string, options: { transient?: boolean; process?: string } = {}): boolean {
    if (!this.holds(this.mustEndpoint(endpoint), options)) return false
    this.sql.all(`UPDATE endpoints SET introduced = 1 WHERE id = ?`, endpoint)
    return true
  }

  /** a hook printed a stop's nudges: each delivery to `endpoint` among `seqs` is never nudged about again; how many it marked */
  nudged(endpoint: string, seqs: unknown, options: { transient?: boolean; process?: string } = {}): number {
    const list = seqList(seqs)
    if (!this.holds(this.mustEndpoint(endpoint), options)) return 0
    const now = this.now()
    let marked = 0
    for (const seq of list)
      marked += this.sql.all(
        `UPDATE deliveries SET nudged_at = ? WHERE seq = ? AND endpoint = ? AND nudged_at IS NULL RETURNING seq`,
        now,
        seq,
        endpoint,
      ).length
    return marked
  }

  /**
   * a hook or channel showed these deliveries, offered to it under `hold`: no hook offers them again; those of them it marked that are `read`
   * (printed in full) and delivered to `endpoint` are acked, and with `deferred` (a background hook, whose text the harness hands the agent
   * later) still listed by {@link inbox} until that settles ({@link settle}) and marked delivered rather than read ({@link receipts}) until
   * the agent acks it itself; how many it marked
   */
  injected(seqs: unknown, hold: unknown, options: { endpoint?: string; read?: unknown; deferred?: boolean } = {}): number {
    const list = seqList(seqs)
    if (typeof hold !== "string") return 0
    const read = new Set(options.read === undefined || options.endpoint === undefined ? [] : seqList(options.read))
    const now = this.now()
    let marked = 0
    let acked = 0
    for (const seq of list) {
      const hit = this.sql.all(
        `UPDATE deliveries SET injected_at = ? WHERE seq = ? AND offered_hold = ? AND injected_at IS NULL RETURNING seq`,
        now,
        seq,
        hold,
      ).length
      marked += hit
      if (hit && read.has(seq)) {
        const deferred = options.deferred === true ? now : null
        acked += this.sql.all(
          `UPDATE deliveries SET acked_at = ?, deferred_at = ?, deferred_ack = ? WHERE seq = ? AND endpoint = ? AND acked_at IS NULL RETURNING seq`,
          now,
          deferred,
          deferred && 1,
          seq,
          options.endpoint!,
        ).length
      }
    }
    if (acked) this.audit("ack", options.endpoint!, null, { count: acked, via: "inject" })
    return marked
  }

  /**
   * whether a caller acts for the harness process holding the endpoint: any non-hook caller, a hook of that process (equal keys, or a bare and a
   * full key of one pid), or any hook when no process holds it. A hook of another process takes the endpoint over once the holder is gone (a
   * harness restarted under the same session key); while it runs, that hook is a child that inherited the key and acts for nothing.
   */
  private holds(row: EndpointRow, options: HookReport, preview = false): boolean {
    if (!options.transient || row.process === null) return true
    if (options.process === undefined) return false
    if (sameHarness(row.process, options.process)) return true
    const pid = Number(/^pid:(\d+)/.exec(row.process)?.[1])
    if (!pid || this.alive(pid)) return false
    if (preview) return true
    const taken = one<{ report_epoch: number }>(
      this.sql,
      `UPDATE endpoints SET ${RESET_REPORTS}, process_key = NULL, process = ? WHERE id = ? AND process = ? AND report_epoch = ? RETURNING report_epoch`,
      options.process,
      row.id,
      row.process,
      row.report_epoch,
    )
    if (!taken) return false
    if (options.reportEpoch === row.report_epoch) {
      options.reportEpoch = taken.report_epoch
      options.onTakeover?.(taken.report_epoch)
    }
    row.process_key = null
    row.hook_reported = row.tool_reported = 0
    row.report_key = null
    row.report_session = null
    row.report_epoch = taken.report_epoch
    row.process = options.process
    return true
  }

  /** holds deliveries from the hooks for a while under a new hold id; null when there are none */
  private hold(seqs: number[], now: number, holdS: number = LIMITS.injectHoldS): string | null {
    if (!seqs.length) return null
    const hold = newId("hld", now)
    for (const seq of seqs) this.sql.all(`UPDATE deliveries SET offered_until = ?, offered_hold = ? WHERE seq = ?`, now + holdS * 1000, hold, seq)
    return hold
  }

  /**
   * a message delivered to this endpoint and not expired, read or not: by its id; `last`, the newest one, once the endpoint was shown it (read
   * or injected), refused naming its sender while it is unseen; all digits, a seq of its deliveries; or a unique suffix of at least
   * ${MESSAGE_SUFFIX_MIN} characters, such as its {@link shortId}. Null when there is none; invalid_params when the reference is ambiguous
   */
  delivered(endpoint: string, id: unknown): Envelope | null {
    if (typeof id !== "string") throw new RelayError("invalid_params", "id is a message id")
    type Row = MessageRow & { seq: number; shown_at: number | null }
    const query = `SELECT m.*, d.seq AS seq, COALESCE(d.acked_at, d.injected_at) AS shown_at FROM deliveries d JOIN messages m ON m.id = d.message_id WHERE d.endpoint = ? AND d.expires_at > ?`
    const now = this.now()
    const envelope = (row: Row | undefined) => (row ? this.envelope(row, row.seq) : null)
    const exact = one<Row>(this.sql, `${query} AND m.id = ? ORDER BY d.seq LIMIT 1`, endpoint, now, id)
    if (exact) return envelope(exact)
    if (id === "last") {
      const newest = envelope(one<Row>(this.sql, `${query} ORDER BY d.seq DESC LIMIT 1`, endpoint, now))
      if (newest && one<Row>(this.sql, `${query} AND d.seq = ? AND COALESCE(d.acked_at, d.injected_at) IS NULL`, endpoint, now, newest.seq!)) {
        throw new RelayError("invalid_params", `a newer message arrived from ${newest.from.address} (${shortId(newest.id)}); read it first or name the id`)
      }
      return newest
    }
    const seq = /^\d{1,15}$/.test(id) ? one<Row>(this.sql, `${query} AND d.seq = ?`, endpoint, now, Number(id)) : undefined
    if (!MESSAGE_SUFFIX.test(id)) return envelope(seq)
    const rows = this.sql.all<Row>(`${query} AND substr(m.id, -?) = ? ORDER BY d.seq DESC LIMIT 50`, endpoint, now, id.length, id)
    const ids = [...new Set(rows.map((r) => r.id))]
    if (ids.length > 1) {
      const named = ids.slice(0, 5).map((full) => `${shortId(full)} (${full})`)
      throw new RelayError(
        "invalid_params",
        `${id} matches more than one message delivered to you, newest first: ${named.join(", ")}${ids.length > 5 ? ", ..." : ""}; give more of the id`,
      )
    }
    if (seq && rows[0] && seq.id !== rows[0].id)
      throw new RelayError("invalid_params", `${id} is the seq of one message and the short id of another (${shortId(rows[0].id)}); give the full id`)
    return envelope(seq ?? rows[0])
  }

  /**
   * a message `endpoint` sent, by its id, a unique suffix of at least ${MESSAGE_SUFFIX_MIN} characters such as its {@link shortId}, or `last`
   * (the newest it sent), with when each recipient read it (acked), or when a background hook delivered it (acked by that showing, the agent
   * gets it with its next request, `delivered_at` and no `read_at`), and when a hook or channel showed it; a recipient still waiting for a
   * `swarm spawn` to join is named by the spawn's address. not_found when it sent no such message; invalid_params when a suffix names more
   * than one
   */
  receipts(endpoint: string, id: unknown): MessageReceipts {
    if (typeof id !== "string" || !id.trim()) throw new RelayError("invalid_params", "id is a message id")
    type Row = { id: string; thread: string; created_at: number }
    const sent = `SELECT id, thread, created_at FROM messages WHERE from_ep = ?`
    let rows =
      id === "last" ? this.sql.all<Row>(`${sent} ORDER BY created_at DESC, id DESC LIMIT 1`, endpoint) : this.sql.all<Row>(`${sent} AND id = ?`, endpoint, id)
    if (!rows.length && MESSAGE_SUFFIX.test(id))
      rows = this.sql.all<Row>(`${sent} AND substr(id, -?) = ? ORDER BY created_at DESC LIMIT 6`, endpoint, id.length, id)
    if (rows.length > 1) {
      const named = rows.slice(0, 5).map((row) => `${shortId(row.id)} (${row.id})`)
      throw new RelayError(
        "invalid_params",
        `${id} matches more than one message you sent, newest first: ${named.join(", ")}${rows.length > 5 ? ", ..." : ""}; give more of the id`,
      )
    }
    const message = rows[0]
    if (!message) throw new RelayError("not_found", `no message ${id} that you sent`)
    const deliveries = this.sql.all<{ endpoint: string; acked_at: number | null; injected_at: number | null; deferred_ack: number | null }>(
      `SELECT endpoint, acked_at, injected_at, deferred_ack FROM deliveries WHERE message_id = ? ORDER BY seq`,
      message.id,
    )
    const address = (key: string) => {
      const pending = key.startsWith(pendingKey(""))
        ? one<{ name: string | null }>(this.sql, `SELECT name FROM grants WHERE token_hash = ?`, key.slice(pendingKey("").length))
        : undefined
      return pending?.name ? `${this.user}/${pending.name}` : this.addressOf(key)
    }
    return {
      id: message.id,
      thread: message.thread,
      age_s: Math.max(0, Math.floor((this.now() - message.created_at) / 1000)),
      recipients: deliveries.map((d) => ({
        address: address(d.endpoint),
        ...(d.deferred_ack ? { read_at: null, delivered_at: iso(d.acked_at) } : { read_at: iso(d.acked_at) }),
        shown_at: iso(d.injected_at),
      })),
    }
  }

  /**
   * another endpoint's message in a thread `endpoint` sent or got a message in, by its id or a unique suffix of at least ${MESSAGE_SUFFIX_MIN}
   * characters: enough to reply to it, never its body. Null when there is none; invalid_params when the suffix names more than one
   */
  threadMessage(endpoint: string, id: unknown): ThreadMessage | null {
    const row = this.memberMessage(endpoint, id)
    if (!row || row.from_ep === endpoint) return null
    const sender = this.byId(row.from_ep)
    return {
      id: row.id,
      thread: row.thread,
      kind: row.kind,
      created_at: iso(row.created_at)!,
      from: { address: sender ? this.address(sender) : row.from_ep, endpoint: row.from_ep },
    }
  }

  private memberMessage(endpoint: string, id: unknown): MessageRow | undefined {
    if (typeof id !== "string") throw new RelayError("invalid_params", "id is a message id")
    const member = `EXISTS (SELECT 1 FROM messages t WHERE t.thread = m.thread AND (t.from_ep = ? OR EXISTS (SELECT 1 FROM deliveries d WHERE d.message_id = t.id AND d.endpoint = ?)))`
    const exact = one<MessageRow>(this.sql, `SELECT * FROM messages m WHERE m.id = ? AND ${member}`, id, endpoint, endpoint)
    if (exact || !MESSAGE_SUFFIX.test(id)) return exact
    const rows = this.sql.all<MessageRow>(
      `SELECT * FROM messages m WHERE substr(m.id, -?) = ? AND ${member} ORDER BY m.created_at DESC LIMIT 50`,
      id.length,
      id,
      endpoint,
      endpoint,
    )
    if (rows.length > 1) {
      const named = rows.slice(0, 5).map((row) => `${shortId(row.id)} (${row.id})`)
      throw new RelayError(
        "invalid_params",
        `${id} matches more than one message in your threads, newest first: ${named.join(", ")}${rows.length > 5 ? ", ..." : ""}; give more of the id`,
      )
    }
    return rows[0]
  }

  /** whether `endpoint` sent or got a message in `thread` */
  private member(thread: string, endpoint: string): boolean {
    return (
      one(
        this.sql,
        `SELECT 1 FROM messages m WHERE thread = ? AND (from_ep = ? OR EXISTS (SELECT 1 FROM deliveries WHERE message_id = m.id AND endpoint = ?)) LIMIT 1`,
        thread,
        endpoint,
        endpoint,
      ) !== undefined
    )
  }

  /**
   * the message a reply from `from` names: one in a thread it sent or got a message in. Only one it got passes the scope as a reply
   * ({@link decide}), so a reply to another message of the thread reaches no one an ordinary send would not
   */
  private replyParent(from: string, id: unknown, reply = false): MessageRow {
    const parent = one<MessageRow>(this.sql, `SELECT * FROM messages WHERE id = ?`, String(id))
    // the human may answer an open decision after the sweep dropped the delivery it acknowledged
    const open = reply && parent && storedDecision(parent.decision) && parent.answered_at === null && parent.expires_at > this.now() && from === this.humanId()
    if (!parent || !(open || this.member(parent.thread, from))) throw new RelayError("not_found", `no message ${id} to reply to`)
    return parent
  }

  /**
   * a send's thread as named: a thread's id as is, else a message in a thread `from` is in (by id or unique suffix) names that thread; an unknown
   * message id is no thread to continue, any other name a new thread
   */
  private threadRef(from: string, name: string | null): string | null {
    if (name === null || one(this.sql, `SELECT 1 FROM messages WHERE thread = ? LIMIT 1`, name)) return name
    const message = this.memberMessage(from, name)
    if (message) return message.thread
    if (name.startsWith("msg_")) throw new RelayError("not_found", `no thread ${name} to continue`)
    return name
  }

  /** reading messages counts as receiving them for the causal hop */
  private received(endpoint: string, rows: MessageRow[], now: number): void {
    if (!rows.length) return
    const hop = Math.max(...rows.map((row) => row.hop))
    this.sql.all(
      `UPDATE endpoints SET last_received_at = ?, last_received_hop = MAX(?, CASE WHEN last_received_at >= ? THEN COALESCE(last_received_hop, 0) ELSE 0 END) WHERE id = ?`,
      now,
      hop,
      now - LIMITS.causalWindowS * 1000,
      endpoint,
    )
  }

  hasUnread(endpoint: string, after = 0): boolean {
    return (
      one(this.sql, `SELECT 1 FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ? AND seq > ? LIMIT 1`, endpoint, this.now(), after) !==
      undefined
    )
  }

  /** marks these deliveries to `endpoint` read, one a background hook's showing acked ({@link injected}) read now too; how many were unread */
  ack(endpoint: string, seqs: unknown): number {
    let acked = 0
    for (const seq of seqList(seqs)) {
      acked += this.sql.all(
        `UPDATE deliveries SET acked_at = ? WHERE seq = ? AND endpoint = ? AND acked_at IS NULL RETURNING seq`,
        this.now(),
        seq,
        endpoint,
      ).length
      this.sql.all(
        `UPDATE deliveries SET acked_at = ?, deferred_ack = NULL WHERE seq = ? AND endpoint = ? AND deferred_ack IS NOT NULL`,
        this.now(),
        seq,
        endpoint,
      )
      this.sql.all(`UPDATE deliveries SET deferred_at = NULL WHERE seq = ? AND endpoint = ? AND deferred_at IS NOT NULL`, seq, endpoint)
    }
    if (acked) this.audit("ack", endpoint, null, { count: acked })
    return acked
  }

  /**
   * the first reply to a request this endpoint sent, delivered to it from an endpoint the request was delivered to (any, for one the hub
   * forwarded); null while there is none. Reading it counts as receiving for the causal hop
   */
  replyTo(endpoint: string, request: string): Envelope | null {
    const asked = one<MessageRow>(this.sql, `SELECT * FROM messages WHERE id = ?`, request)
    if (!asked || asked.from_ep !== endpoint) throw new RelayError("not_found", `no request ${request} from this endpoint`)
    const now = this.now()
    const row = this.firstReply(endpoint, request, now)
    if (!row) return null
    this.received(endpoint, [row], now)
    return this.envelope(row, row.seq)
  }

  private firstReply(endpoint: string, request: string, now: number) {
    // a decision is answered by the human it asked, whatever became of its delivery
    const decision = storedDecision(one<{ decision: string | null }>(this.sql, `SELECT decision FROM messages WHERE id = ?`, request)?.decision) !== undefined
    const answerer = decision
      ? `m.from_ep = ?`
      : `(m.from_ep IN (SELECT a.endpoint FROM deliveries a WHERE a.message_id = m.reply_to) OR NOT EXISTS (SELECT 1 FROM deliveries a WHERE a.message_id = m.reply_to))`
    return one<MessageRow & { seq: number }>(
      this.sql,
      `SELECT m.*, d.seq AS seq FROM messages m JOIN deliveries d ON d.message_id = m.id
       WHERE m.reply_to = ? AND m.kind = 'reply' AND d.endpoint = ? AND d.expires_at > ? AND ${answerer}
       ORDER BY d.seq LIMIT 1`,
      request,
      endpoint,
      now,
      ...(decision ? [this.humanId()] : []),
    )
  }

  /**
   * the recipients of `request` that were present for it, when every one of them has ended since (its session ended, it is done, or it has been
   * offline for ASK_ENDED_GRACE_MS), with their status state; null while one has not or none was present. `present`: the recipients not offline at the send; without it, those present now or seen since the send
   */
  requestEnded(endpoint: string, request: string, present?: string[]): { address: string; state: StatusState | null }[] | null {
    const asked = one<MessageRow>(this.sql, `SELECT * FROM messages WHERE id = ?`, request)
    if (!asked || asked.from_ep !== endpoint) throw new RelayError("not_found", `no request ${request} from this endpoint`)
    const now = this.now()
    const rows = this.sql
      .all<EndpointRow>(
        `SELECT * FROM endpoints WHERE id IN (SELECT endpoint FROM deliveries WHERE message_id = ?) AND id != ? ORDER BY handle`,
        request,
        endpoint,
      )
      .filter((row) =>
        present
          ? present.includes(row.id)
          : this.presence(row, now) !== "offline" || Math.max(row.last_seen ?? 0, row.hook_seen ?? 0, row.hook_ended ?? 0) >= asked.created_at,
      )
    const gone = (row: EndpointRow): boolean =>
      this.presence(row, now) === "offline" &&
      ((row.hook_ended ?? 0) >= asked.created_at || row.status_state === "done" || now - Math.max(row.last_seen ?? 0, row.hook_seen ?? 0) >= ASK_ENDED_GRACE_MS)
    if (!rows.length || !rows.every(gone)) return null
    return rows.map((row) => ({ address: this.address(row), state: row.status_state as StatusState | null }))
  }

  requestExpired(request: string): boolean {
    const asked = one<{ expires_at: number }>(this.sql, `SELECT expires_at FROM messages WHERE id = ?`, request)
    return !asked || asked.expires_at <= this.now()
  }

  /** oldest first: with `since`, the first rows after it, so a pager never skips one, else the newest; with `scope`, only the scope_* events; with `judge`, only judge_*; with `peek`, only peek and peek_set; with `viewer`, only rows of endpoints it sees that name no address it does not */
  log(
    options: {
      since?: number | undefined
      limit?: number | undefined
      endpoint?: string | undefined
      scope?: boolean | undefined
      judge?: boolean | undefined
      peek?: boolean | undefined
      viewer?: string | undefined
    } = {},
  ): AuditRow[] {
    const limit = Math.min(Math.max(1, Math.floor(options.limit ?? 200)), 1000)
    const forward = options.since !== undefined
    const rows = this.sql.all<{ id: number; at: number; event: string; endpoint: string | null; ref: string | null; detail: string }>(
      `SELECT * FROM audit WHERE id > ? ${options.endpoint ? "AND endpoint = ?" : ""} ${options.scope ? "AND substr(event, 1, 6) = 'scope_'" : ""} ${options.judge ? "AND substr(event, 1, 6) = 'judge_'" : ""} ${options.peek ? "AND event IN ('peek', 'peek_set')" : ""} ORDER BY id ${forward ? "ASC" : "DESC"} LIMIT ?`,
      ...([Math.max(0, Math.floor(options.since ?? 0)), ...(options.endpoint ? [options.endpoint] : []), limit] as SqlValue[]),
    )
    const names = this.names()
    const seen = options.viewer === undefined ? null : this.visibleTo(options.viewer)
    const users = this.addressUsers().map((user) => user.replace(/[.*+?^${}()|[\]\\]/g, "\\$&"))
    const address = new RegExp(`(?<![A-Za-z0-9._/-])(?:${users.join("|")})/[A-Za-z0-9._/-]*`, "g")
    const named = new Map<string, boolean>()
    const shown = (text: string): boolean => {
      if (!named.has(text)) {
        const row = this.lookup(text)
        named.set(text, row !== undefined && seen!.has(this.address(row)))
      }
      return named.get(text)!
    }
    const hidden = (value: unknown): boolean => {
      if (typeof value === "string") return [...value.matchAll(address)].some((match) => !shown(match[0]))
      if (Array.isArray(value)) return value.some(hidden)
      return typeof value === "object" && value !== null && Object.values(value).some(hidden)
    }
    const listed = (forward ? rows : rows.reverse())
      .map((row) => ({
        id: row.id,
        at: iso(row.at)!,
        event: row.event,
        endpoint: row.endpoint ? (names.get(row.endpoint) ?? row.endpoint) : null,
        ref: row.ref,
        detail: JSON.parse(row.detail) as Record<string, unknown>,
      }))
      .filter((row) => !seen || (row.endpoint !== null && seen.has(row.endpoint) && !hidden(row.ref) && !hidden(row.detail)))
    const visible = options.viewer === undefined ? listed : this.topicRowsFor(options.viewer, listed)
    return visible.map((row) => (seen && row.event.startsWith("judge_") ? { ...row, detail: judgeDetailForAgents(row.detail) } : row))
  }

  /** drops what expired: deliveries, message bodies past their grace, old guard state and old audit rows */
  sweep(): void {
    const now = this.now()
    this.sql.all(`DELETE FROM deliveries WHERE expires_at <= ? OR (acked_at IS NOT NULL AND acked_at <= ?)`, now, now - LIMITS.purgeAfterS * 1000)
    this.sql.all(
      `DELETE FROM deliveries WHERE substr(endpoint, 1, 6) = 'spawn:' AND substr(endpoint, 7) NOT IN (SELECT token_hash FROM grants WHERE used_by IS NULL AND revoked_at IS NULL AND expires_at > ?)`,
      now,
    )
    this.sql.all(`DELETE FROM topic_retained WHERE message_id IN (SELECT id FROM messages WHERE expires_at <= ?)`, now)
    this.sql.all(
      `DELETE FROM messages WHERE expires_at <= ? AND id NOT IN (SELECT message_id FROM deliveries) AND id NOT IN (SELECT message_id FROM topic_retained)`,
      now - LIMITS.purgeAfterS * 1000,
    )
    this.sql.all(`DELETE FROM idempotency WHERE created_at <= ?`, now - LIMITS.idempotencyS * 1000)
    for (const [id, entry] of this.unsettledPublishes) if (entry.at <= now - LIMITS.idempotencyS * 1000) this.unsettledPublishes.delete(id)
    this.sql.all(`DELETE FROM obj_grant_receipts WHERE expires_at <= ?`, now)
    for (const job of this.sql.all<{ worker: string; op_id: string }>(
      `SELECT worker, op_id FROM obj_bridge_grants WHERE spend IS NOT NULL AND expires_at <= ?`,
      now,
    ))
      this.objGrantDrop(job)
    this.sql.all(`DELETE FROM pair_events WHERE at <= ?`, now - 3600 * 1000)
    this.sql.all(`DELETE FROM blocks WHERE until <= ?`, now)
    this.endExited(now)
    this.settleOffline(now)
    this.settleRevived(now)
    this.retireEndpoints(now)
    this.objectives.sweepChats()
    const unreferenced = this.sql
      .all<{ id: string }>(
        `SELECT id FROM endpoints WHERE ${this.retentionKinds()} AND connections = 0 AND COALESCE(last_seen, created_at) <= ? AND (hibernate IS NULL OR revive IS NULL)
         AND id NOT IN (SELECT endpoint FROM deliveries) AND id NOT IN (SELECT from_ep FROM messages) AND id NOT IN (SELECT parent_ep FROM endpoints WHERE parent_ep IS NOT NULL)
         AND id NOT IN (SELECT spawner FROM spawn_via) AND NOT (${this.purgeKeeps()})`,
        now - LIMITS.handleBoundS * 1000,
      )
      .map((r) => r.id)
    for (let i = 0; i < unreferenced.length; i += 50) {
      const chunk = unreferenced.slice(i, i + 50)
      this.tx(() => {
        for (const id of chunk) this.objRelease(id)
        this.sql.all(`DELETE FROM aliases WHERE endpoint IN (${chunk.map(() => "?").join(", ")})`, ...chunk)
        this.sql.all(`DELETE FROM endpoints WHERE id IN (${chunk.map(() => "?").join(", ")})`, ...chunk)
        this.objIdentityChanged(chunk)
      })
    }
    this.sql.all(`DELETE FROM audit WHERE at <= ${SQL_NOW_MS} - ${LIMITS.auditKeepS * 1000}`)
    this.sql.all(
      `DELETE FROM audit WHERE id IN (SELECT id FROM audit WHERE event IN (${NOISE_SQL}) AND at <= ${SQL_NOW_MS} - ${NOISE_KEEP_S * 1000} LIMIT ${NOISE_PRUNE_ROWS})`,
    )
    this.sql.all(`DELETE FROM grants WHERE expires_at <= ? AND (used_by IS NULL OR used_by NOT IN (SELECT id FROM endpoints))`, now)
    this.sql.all(`DELETE FROM tree_events WHERE at <= ?`, now - 3600 * 1000)
    this.sql.all(`DELETE FROM group_members WHERE endpoint NOT IN (SELECT id FROM endpoints)`)
    for (const { id } of this.sql.all<{ id: string }>(`SELECT id FROM topics WHERE owner NOT IN (SELECT id FROM endpoints)`)) this.dropTopic(id)
    this.pruneTopics()
    for (const table of ["topic_subs", "topic_members"])
      this.sql.all(`DELETE FROM ${table} WHERE endpoint NOT IN (SELECT id FROM endpoints WHERE substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}')`)
    this.sql.all(
      `DELETE FROM peek_turns WHERE endpoint NOT IN (SELECT id FROM endpoints WHERE peek IS NOT NULL AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}')`,
    )
    for (const group of this.sql.all<GroupRow>(`SELECT * FROM groups WHERE pinned = 0 AND tree IS NOT NULL`)) {
      const root = this.byId(group.tree!)
      const seen = one(
        this.sql,
        `SELECT 1 FROM endpoints WHERE (id = ? OR tree = ?) AND (connections > 0 OR MAX(COALESCE(last_seen, created_at), COALESCE(hook_seen, 0)) > ?) LIMIT 1`,
        group.tree,
        group.tree,
        now - LIMITS.groupIdleS * 1000,
      )
      if (!root || root.handle.startsWith(GONE_PREFIX) || !seen) this.dropGroup(group.name)
    }
  }

  /** ends the hook presence of local agent endpoints whose harness process exited without a session_end, as one would, and lapses wakes whose hook waker never came back */
  endExited(now = this.now()): void {
    const alive = new Map<number, boolean>()
    for (const { id, process } of this.sql.all<{ id: string; process: string }>(
      `SELECT id, process FROM endpoints WHERE kind = 'agent' AND connections = 0 AND hook_seen IS NOT NULL AND process IS NOT NULL`,
    )) {
      const pid = Number(/^pid:(\d+)/.exec(process)?.[1])
      if (!pid) continue
      if (!alive.has(pid)) alive.set(pid, this.alive(pid))
      const row = alive.get(pid) ? undefined : this.byId(id)
      if (!row || !this.localRow(row)) continue
      this.sql.all(
        `UPDATE endpoints SET ${RESET_REPORTS}, hook_seen = NULL, hook_ended = ?, session = NULL, wake = CASE WHEN wakers = 0 AND NOT ${BROKER_WAKE_SQL} THEN NULL ELSE wake END WHERE id = ? AND connections = 0`,
        now,
        row.id,
      )
    }
    for (const row of this.sql.all<EndpointRow>(
      `SELECT * FROM endpoints WHERE wake IS NOT NULL AND wakers = 0 AND waker_left < ?`,
      now - LIMITS.restartGraceS * 1000,
    ))
      if (this.localRow(row)) this.lapseWake(row.id, now)
  }

  /** an agent endpoint left offline drops a working or waiting status, which no one is left to keep current */
  private settleOffline(now: number): void {
    for (const row of this.sql.all<EndpointRow>(
      `SELECT * FROM endpoints WHERE kind = 'agent' AND connections = 0 AND status_state IN ('working', 'waiting')`,
    )) {
      if (this.localRow(row) && this.presence(row, now) === "offline")
        this.sql.all(`UPDATE endpoints SET status_state = NULL, status_note = NULL WHERE id = ?`, row.id)
    }
  }

  private retentionKinds(): string {
    if (!this.retention.proxies || !this.hasRemote) return "kind = 'agent'"
    return `(kind = 'agent' OR (kind IN ('human', 'system') AND remote IS NULL AND substr(handle, 1, ${GONE_PREFIX.length}) = '${GONE_PREFIX}'))`
  }

  /** deletes unreferenced children never named or linked and retired rows, leaves first, up to the retention cap. Audit rows stay. */
  private retireEndpoints(now: number): number {
    const { afterS, max } = this.retention
    if (afterS === Infinity || !(max > 0)) return 0
    const cutoff = now - afterS * 1000
    const held = one(this.sql, `SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'judge_holds'`)
      ? `AND id NOT IN (SELECT from_ep FROM judge_holds WHERE state IN ('held', 'releasing'))`
      : ""
    let retired = 0
    for (let pass = 0; pass < 8 && retired < max; pass++) {
      const ids: string[] = []
      for (const row of this.sql.all<EndpointRow>(
        `SELECT * FROM endpoints WHERE ${this.retentionKinds()} AND connections = 0
         AND ((parent_ep IS NOT NULL AND named IS NULL AND linked IS NULL) OR substr(handle, 1, ${GONE_PREFIX.length}) = '${GONE_PREFIX}')
         AND COALESCE(last_seen, created_at) <= ? AND COALESCE(hook_seen, 0) <= ? AND COALESCE(hook_ended, 0) <= ?
         AND hibernate IS NULL AND wake IS NULL AND wakers = 0 AND wake_ticket IS NULL AND hold_ref IS NULL
         AND id NOT IN (SELECT parent_ep FROM endpoints WHERE parent_ep IS NOT NULL)
         AND id NOT IN (SELECT spawner FROM spawn_via)
         AND id NOT IN (SELECT tree FROM endpoints WHERE tree IS NOT NULL AND tree != id)
         AND id NOT IN (SELECT endpoint FROM deliveries WHERE acked_at IS NULL AND expires_at > ?)
         AND id NOT IN (SELECT from_ep FROM messages WHERE expires_at > ?)
         AND id NOT IN (SELECT d.endpoint FROM deliveries d JOIN messages m ON m.id = d.message_id WHERE d.expires_at > ? AND (m.kind = 'request' OR m.require_reply = 1))
         ${held}
         AND id NOT IN (SELECT owner FROM groups) AND id NOT IN (SELECT tree FROM groups WHERE tree IS NOT NULL)
         AND id NOT IN (SELECT subject FROM admins)
         AND id NOT IN (SELECT issuer FROM grants WHERE revoked_at IS NULL AND expires_at > ?)
         AND id NOT IN (SELECT under FROM grants WHERE revoked_at IS NULL AND expires_at > ?)
         AND id NOT IN (SELECT used_by FROM grants WHERE used_by IS NOT NULL AND revoked_at IS NULL AND expires_at > ?)
         ORDER BY COALESCE(last_seen, created_at), id`,
        cutoff,
        cutoff,
        cutoff,
        now,
        now,
        now,
        now,
        now,
        now,
      )) {
        if (ids.length >= max - retired) break
        if (this.localRow(row) && !this.hibernated(row) && (row.process === null || !this.running(row.process))) ids.push(row.id)
      }
      if (!ids.length) break
      this.tx(() => {
        for (const id of ids) this.objRelease(id)
        for (let i = 0; i < ids.length; i += 50) {
          const chunk = ids.slice(i, i + 50)
          const marks = chunk.map(() => "?").join(", ")
          for (const [table, column] of [
            ["deliveries", "endpoint"],
            ["group_members", "endpoint"],
            ["peek_turns", "endpoint"],
            ["activity", "endpoint"],
            ["idempotency", "from_ep"],
            ["aliases", "endpoint"],
            ["endpoints", "id"],
          ] as const)
            this.sql.all(`DELETE FROM ${table} WHERE ${column} IN (${marks})`, ...chunk)
        }
        this.objIdentityChanged(ids)
      })
      retired += ids.length
    }
    return retired
  }

  // activity

  /**
   * A harness hook's activity event: metadata only, credentials redacted, the newest ${LIMITS.activityKeep} kept.
   * `session_end` ends hook presence and, once no connection holds the endpoint, its session key; any other event from a transient (hook) connection renews it, except for
   * ${LIMITS.hookEndedGraceS} s after a `session_end`, when only a `session_start` does. A hook's `session_end`, and a `session_start`'s reset of the
   * session's stop, push and directive budgets, shown preamble and intro, count only from the harness process that holds the endpoint.
   */
  event(
    endpoint: string,
    params: { kind?: unknown; tool?: unknown; summary?: unknown; agent?: unknown; session_id?: unknown; transcript_path?: unknown; stop_hook_active?: unknown },
    options: HookReport & {
      caller?: string
      callerSession?: string
      processKey?: string
      probe?: SessionProbe
    } = {},
  ): ActivityRow {
    if (typeof params.kind !== "string" || !ACTIVITY_KINDS.includes(params.kind as ActivityKind)) {
      throw new RelayError("invalid_params", `kind must be one of ${ACTIVITY_KINDS.join(", ")}`)
    }
    const tool = cleanText(params.tool, "tool", 64)
    const summary = cleanText(params.summary, "summary", 4096)
    const agent = cleanText(params.agent, "agent", 64)
    const now = this.now()
    const row = one<{ id: number }>(
      this.sql,
      `INSERT INTO activity (at, endpoint, kind, tool, summary, agent) VALUES (?, ?, ?, ?, ?, ?) RETURNING id`,
      now,
      endpoint,
      params.kind,
      tool ? redactSecrets(tool) : null,
      summary ? redactSecrets(summary).slice(0, LIMITS.activitySummaryChars) : null,
      agent ? redactSecrets(agent) : null,
    )!
    this.sql.all(`DELETE FROM activity WHERE id <= ?`, row.id - LIMITS.activityKeep)
    const current = this.mustEndpoint(endpoint)
    const caller = options.caller ?? options.process
    const holding = current.process === options.process
    const admitted = caller !== options.process
    const eventSession = typeof params.session_id === "string" && HARNESS_SESSION.test(params.session_id) ? params.session_id : null
    let own = (!admitted || holding) && this.holds(current, options)
    if (own && holding && (admitted || (!agent && params.kind !== "session_end")) && options.transient && options.probe && current.harness === "claude-code") {
      const attempt = this.beginSession(
        options.probe,
        "hook",
        current.process,
        current.session,
        options.harnessSession ?? eventSession,
        options.processKey,
        caller,
      )
      if (attempt?.evidence) {
        attempt.evidence.eventSession = eventSession
        if (admitted || attempt.evidence.skew) attempt.session = options.callerSession ?? (current.session ? (caller ?? null) : null)
      }
      if (admitted && (!attempt || this.resolveInstance(attempt, endpoint)?.id !== endpoint)) own = false
      if (!own || agent || params.kind === "session_end") delete options.probe.attempt
      else {
        const accepted = this.acceptedKey(current, attempt, current.process, caller === current.process)
        if (accepted && accepted !== current.process_key) this.sql.all("UPDATE endpoints SET process_key = ? WHERE id = ?", accepted, current.id)
      }
    }
    if (own && !agent) this.reportHook(current, options, eventSession, params.kind === "session_end")
    if (own && !agent && options.transient) this.sql.all("UPDATE endpoints SET hook_owned = ? WHERE id = ?", now, endpoint)
    if (own && !agent && params.kind === "tool") {
      this.settle(endpoint)
      this.turnRuns(endpoint, options.transient ? now : null)
    }
    if (own && !agent && params.kind === "stop") this.sql.all(`UPDATE endpoints SET hook_turn = NULL WHERE id = ?`, endpoint)
    if (own && !agent && eventSession) {
      if (params.kind === "session_end" || (params.kind === "stop" && params.stop_hook_active === true))
        this.finishStop(current, { kind: params.kind, session: eventSession })
      const sessionChange = params.kind === "session_start" && (summary === "clear" || summary === "resume" || summary === "compact")
      if (current.harness !== "claude-code" || !current.harness_session || current.harness_session === eventSession || sessionChange) {
        this.sql.all(
          `UPDATE endpoints SET harness_session = ?, harness_transcript = ? WHERE id = ?`,
          eventSession,
          transcriptPath(params.transcript_path, eventSession),
          endpoint,
        )
      }
    }
    if (params.kind === "session_end") {
      if (own)
        this.sql.all(
          `UPDATE endpoints SET hook_seen = NULL, hook_turn = NULL, hook_ended = ?, session = CASE WHEN connections = 0 THEN NULL ELSE session END,
           wake = CASE WHEN wakers = 0 AND NOT ${BROKER_WAKE_SQL} THEN NULL ELSE wake END WHERE id = ?`,
          now,
          endpoint,
        )
    } else if (params.kind === "session_start") {
      if (this.awaitsTicket(this.mustEndpoint(endpoint))) this.sql.all(`UPDATE endpoints SET wake_tried = ? WHERE id = ?`, now, endpoint)
      else this.wakeDone(endpoint, "session_start")
      if (own) this.turnRuns(endpoint, null)
      const fresh = own && summary !== "compact" && summary !== "resume"
      this.sql.all(
        `UPDATE endpoints SET hook_seen = COALESCE(?, hook_seen), hook_turn = CASE WHEN ? THEN NULL ELSE hook_turn END, hook_ended = NULL,
         stop_blocks = CASE WHEN ? THEN 0 ELSE stop_blocks END, pushes = CASE WHEN ? THEN 0 ELSE pushes END,
         briefed = CASE WHEN ? THEN NULL ELSE briefed END, introduced = CASE WHEN ? THEN NULL ELSE introduced END, directive_holds = CASE WHEN ? THEN NULL ELSE directive_holds END,
         title = CASE WHEN ? AND title = title_auto THEN NULL ELSE title END, title_auto = CASE WHEN ? THEN NULL ELSE title_auto END WHERE id = ?`,
        options.transient ? now : null,
        fresh ? 1 : 0,
        own ? 1 : 0,
        own ? 1 : 0,
        own ? 1 : 0,
        own ? 1 : 0,
        own ? 1 : 0,
        fresh ? 1 : 0,
        fresh ? 1 : 0,
        endpoint,
      )
    } else if (options.transient) {
      this.sql.all(
        `UPDATE endpoints SET hook_seen = ? WHERE id = ? AND (hook_ended IS NULL OR hook_ended < ?)`,
        now,
        endpoint,
        now - LIMITS.hookEndedGraceS * 1000,
      )
    }
    this.touch(endpoint)
    return this.activity({ since: row.id - 1, limit: 1 })[0]!
  }

  /** with `viewer`, only the activity of endpoints it sees, and its own */
  activity(
    options: {
      since?: number | undefined
      limit?: number | undefined
      endpoint?: string | undefined
      viewer?: string | undefined
      /** only these endpoint ids' rows */
      among?: string[] | undefined
    } = {},
  ): ActivityRow[] {
    const limit = Math.min(Math.max(1, Math.floor(options.limit ?? 100)), 1000)
    const seen = options.viewer === undefined ? null : this.visibleRows(this.mustEndpoint(options.viewer)).map((row) => row.id)
    const visible = options.among === undefined ? seen : seen ? options.among.filter((id) => seen.includes(id)) : options.among
    const rows = this.sql.all<{
      id: number
      at: number
      endpoint: string
      kind: ActivityKind
      tool: string | null
      summary: string | null
      agent: string | null
    }>(
      `SELECT * FROM activity WHERE id > ? ${options.endpoint ? "AND endpoint = ?" : ""} ${visible ? `AND endpoint IN (SELECT value FROM json_each(?))` : ""}
       ORDER BY id ${options.since ? "ASC" : "DESC"} LIMIT ?`,
      ...([
        Math.max(0, Math.floor(options.since ?? 0)),
        ...(options.endpoint ? [options.endpoint] : []),
        ...(visible ? [JSON.stringify(visible)] : []),
        limit,
      ] as SqlValue[]),
    )
    const names = this.names()
    const ordered = options.since ? rows : rows.reverse()
    return ordered.map((row) => ({ ...row, at: iso(row.at)!, endpoint: names.get(row.endpoint) ?? row.endpoint }))
  }

  /** the fleet right now: every listed endpoint, the latest activity, and the unread mail of each endpoint the viewer sees, listed or not */
  snapshot(
    options: { all?: boolean | undefined; historic?: boolean | undefined; activity?: number | undefined; viewer?: string | undefined } = {},
    live?: Map<string, SessionPresence>,
  ): {
    endpoints: EndpointView[]
    activity: ActivityRow[]
    unread: Record<string, number>
  } {
    return this.pass(() => this.snapshotNow(options, live))
  }

  private snapshotNow(options: Parameters<RelayCore["snapshot"]>[0] & {}, live?: Map<string, SessionPresence>): ReturnType<RelayCore["snapshot"]> {
    const endpoints = this.list({ all: options.all, historic: options.historic, viewer: options.viewer }, live, false)
    const viewer = options.viewer === undefined ? undefined : this.mustEndpoint(options.viewer)
    const unread: Record<string, number> = {}
    for (const { endpoint, n } of this.unreadCounts(this.now())) {
      const row = this.byId(endpoint)
      if (
        row &&
        row.kind !== "system" &&
        !row.handle.startsWith(GONE_PREFIX) &&
        this.listable(row) &&
        (!viewer || row.id === viewer.id || this.mayMessage(viewer, row, viewer.kind === "human"))
      )
        unread[this.address(row)] = n
    }
    return {
      endpoints,
      activity: this.activity({ limit: options.activity ?? 50, viewer: options.viewer, among: endpoints.map((row) => row.id) }),
      unread,
    }
  }

  /** each endpoint's count of unacked, unexpired deliveries */
  protected unreadCounts(now: number): { endpoint: string; n: number }[] {
    return this.sql.all(`SELECT endpoint, COUNT(*) AS n FROM deliveries WHERE acked_at IS NULL AND expires_at > ? GROUP BY endpoint`, now)
  }

  /** the views of the rows a claim may land on (its session, handle or process key, or the human), read before it runs */
  claimViews(claim: unknown, human = false): Map<string, EndpointView> {
    const fields = (typeof claim === "object" && claim !== null ? claim : {}) as Record<string, unknown>
    const key = (name: string): string | null => (typeof fields[name] === "string" ? (fields[name] as string) : null)
    const handle = human ? HUMAN_HANDLE : key("handle")
    const alias = handle && fields.exact === true && fields.subagent == null ? this.exactAlias(handle) : undefined
    const now = this.now()
    this.endExited(now)
    this.settleOffline(now)
    const pid = fields.harness === "claude-code" && !fields.exact && !fields.subagent ? processPid(key("process")) : undefined
    return this.pass(() => {
      const rows = this.sql.all<EndpointRow>(
        `SELECT * FROM endpoints WHERE session = ? OR handle = ? OR process = ?`,
        key("session"),
        alias?.handle ?? handle,
        key("process"),
      )
      if (pid) rows.push(...this.processRows(pid))
      return new Map(rows.map((row) => [row.id, this.view(row)]))
    })
  }

  /** an endpoint's public address by id, for notifications */
  addressOf(endpoint: string): string {
    const row = this.byId(endpoint)
    return row ? this.address(row) : endpoint
  }

  // peek

  /**
   * a hook's digest turn for its own endpoint: kept, scrubbed, only while the endpoint's peek is on, the newest ${PEEK.ring}. Quotes of the
   * newest ${PEEK.quoteBodies} bodies delivered to it since its reset are cut
   */
  peekTurn(endpoint: string, params: { role?: unknown; text?: unknown }): { stored: boolean } {
    const role = params?.role
    if (role !== "user" && role !== "assistant") throw new RelayError("invalid_params", "role is user or assistant")
    if (typeof params.text !== "string") throw new RelayError("invalid_params", "text is a string")
    const row = this.mustEndpoint(endpoint)
    if (row.kind !== "agent" || !this.localRow(row) || row.peek === null) return { stored: false }
    const delivered = this.sql
      .all<{ body: string }>(
        `SELECT m.body FROM deliveries d JOIN messages m ON m.id = d.message_id WHERE d.endpoint = ? AND m.created_at > ? ORDER BY d.seq DESC LIMIT ${PEEK.quoteBodies}`,
        row.id,
        row.reset_at ?? -1,
      )
      .map((r) => r.body)
    const text = digestText(params.text, delivered)
    if (!text.trim()) return { stored: false }
    this.sql.all(`INSERT INTO peek_turns (endpoint, at, role, text) VALUES (?, ?, ?, ?)`, row.id, this.now(), role, text)
    this.sql.all(
      `DELETE FROM peek_turns WHERE endpoint = ? AND id NOT IN (SELECT id FROM peek_turns WHERE endpoint = ? ORDER BY id DESC LIMIT ${PEEK.ring})`,
      row.id,
      row.id,
    )
    return { stored: true }
  }

  /**
   * an endpoint's peek level: raised only by the endpoint itself (session or self) or the human at a terminal, lowered by it or anyone with
   * authority over it; off deletes its digest. An ancestor's level is a spawn's grant, never a later raise
   */
  peekSet(actor: ScopeActor, params: { endpoint?: string; level: unknown }): { endpoint: string; peek: PeekLevel | null } {
    const me = this.actorRow(actor)
    const level = peekLevel(params?.level)
    if (level === undefined) throw new RelayError("invalid_params", "level is on, local or off")
    if (params.endpoint === undefined && me.kind !== "agent") throw new RelayError("invalid_params", "the human names the endpoint")
    const target = params.endpoint === undefined ? me : this.peekTarget(params.endpoint)
    if (me.kind === "agent" && target.id !== me.id && !this.authority(me, target)) throw unreachable(params.endpoint)
    const address = this.address(target)
    if (level === target.peek) return { endpoint: address, peek: level }
    if (level !== null) {
      const own = target.id === me.id && actor.kind === "endpoint" && actor.auth !== "lineage"
      if (!own && !this.atTerminal(actor))
        throw this.scopeRefused(actor, me, { target: address, reason: "peek raise" }, "only the endpoint itself or the human at a terminal turns peek on")
    }
    this.sql.all(`UPDATE endpoints SET peek = ? WHERE id = ?`, level, target.id)
    if (level === null) this.sql.all(`DELETE FROM peek_turns WHERE endpoint = ?`, target.id)
    this.audit("peek_set", target.id, null, { ...this.actorDetail(actor, me), target: address, before: target.peek, after: level })
    return { endpoint: address, peek: level }
  }

  private checkPeek(actor: ScopeActor, me: EndpointRow, target: EndpointRow, endpoint: unknown): number {
    const tty = this.atTerminal(actor)
    if (!this.mayPeek(me, target, tty)) throw unreachable(endpoint)
    const now = this.now()
    if (!tty) {
      for (const [limit, windowS, pair] of [
        [this.rates.peekPairPerMinute, 60, true],
        [this.rates.peekTargetPerHour, 3600, false],
      ] as const) {
        if (!Number.isFinite(limit)) continue
        const recent = one<{ n: number; first: number | null }>(
          this.sql,
          `SELECT COUNT(*) AS n, MIN(at) AS first FROM audit WHERE event = 'peek' AND endpoint = ? AND at > ? ${pair ? "AND ref = ?" : ""} AND json_extract(detail, '$.auth') != 'tty'`,
          ...([target.id, now - windowS * 1000, ...(pair ? [me.id] : [])] as SqlValue[]),
        )!
        if (recent.n >= limit) {
          const after = Math.max(1, Math.ceil(((recent.first ?? now) + windowS * 1000 - now) / 1000))
          throw this.refuse(
            me.id,
            "rate_limited",
            `${limit} peeks ${pair ? "of this endpoint" : "of it by anyone"} in ${windowS} s: retry after ${after} s`,
            after,
            { limit, window_s: windowS },
          )
        }
      }
    }
    return now
  }

  private auditPeek(actor: ScopeActor, me: EndpointRow, target: EndpointRow, turns: number, bytes: number) {
    this.audit("peek", target.id, me.id, { ...this.actorDetail(actor, me), turns, bytes, source: turns ? "digest" : "status", level: target.peek })
  }

  /** A local side chat's read of the current incarnation through its verified anchor. */
  peekForChat(source: string, seq: number, at: number): PeekDigest | undefined {
    const target = this.byId(source)
    if (target?.peek !== "local" || target.handle.startsWith(GONE_PREFIX)) return
    const since = Math.max(target.created_at, target.reset_at ?? 0)
    if (at < since || at > this.now()) return
    const actor = { kind: "human", tty: false } as const
    const me = this.actorRow(actor)
    this.checkPeek(actor, me, target, source)
    const rows = this.sql.all<{ at: number; role: PeekTurn["role"]; text: string }>(
      `SELECT at, role, text FROM peek_turns WHERE endpoint = ? AND at BETWEEN ? AND ? AND role IN ('user', 'assistant') ORDER BY id DESC LIMIT ?`,
      source,
      since,
      at,
      PEEK.turnsMax,
    )
    const digest: PeekDigest = { at_seq: seq, at: iso(at)!, turns: [] }
    for (const row of rows.reverse()) {
      const { text } = readText(row.text, PEEK.turnChars)
      if (text.trim()) digest.turns.push({ role: row.role, at: iso(row.at)!, text })
    }
    while (digest.turns.length && utf8Bytes(JSON.stringify(digest)) > PEEK.totalBytes) digest.turns.shift()
    this.auditPeek(
      actor,
      me,
      target,
      digest.turns.length,
      digest.turns.reduce((n, turn) => n + utf8Bytes(turn.text), 0),
    )
    return digest.turns.length ? digest : undefined
  }

  /**
   * another endpoint's last turns, scrubbed and cut: itself; the human at a terminal any local agent; otherwise one with peek on that the actor
   * may message or has authority over. Any refusal is not_found, as for an unknown endpoint. Audited without bodies; nothing reaches the target
   */
  peek(actor: ScopeActor, params: { endpoint: unknown; turns?: unknown; full?: unknown }): PeekResult {
    const me = this.actorRow(actor)
    const turns = params?.turns ?? PEEK.turnsDefault
    if (typeof turns !== "number" || !Number.isInteger(turns) || turns < 1 || turns > PEEK.turnsMax)
      throw new RelayError("invalid_params", `turns is 1 to ${PEEK.turnsMax}`)
    const target = this.peekTarget(params.endpoint)
    const now = this.checkPeek(actor, me, target, params.endpoint)
    const rows = this.sql
      .all<{ at: number; role: PeekTurn["role"]; text: string }>(
        `SELECT at, role, text FROM peek_turns WHERE endpoint = ? ORDER BY id DESC LIMIT ?`,
        target.id,
        turns + 1,
      )
      .reverse()
    const since = target.reset_at ?? 0
    const tools = (after: number, until: number) =>
      this.sql
        .all<{ tool: string }>(
          `SELECT tool FROM activity WHERE endpoint = ? AND kind = 'tool' AND tool IS NOT NULL AND at > ? AND at <= ? ORDER BY id DESC LIMIT ${PEEK.toolsKeep}`,
          target.id,
          after,
          until,
        )
        .map((r) => r.tool)
        .reverse()
    const max = params.full === true ? PEEK.fullChars : PEEK.turnChars
    let truncated = rows.length > turns
    const shown = rows.slice(-turns).map((row, i, all): PeekTurn => {
      const prev = i > 0 ? all[i - 1]!.at : rows.length > turns ? rows[0]!.at : since
      const { text, cut } = readText(row.text, max)
      if (cut) truncated = true
      return { role: row.role, at: iso(row.at)!, text, tools: row.role === "assistant" ? tools(Math.max(prev, since - 1), row.at) : [] }
    })
    const size = () => shown.reduce((n, turn) => n + utf8Bytes(turn.text), 0)
    while (shown.length > 1 && size() > PEEK.totalBytes) {
      shown.shift()
      truncated = true
    }
    const view = this.view(target)
    const result: PeekResult = {
      endpoint: view.address,
      at: iso(now)!,
      level: target.peek,
      source: shown.length ? "digest" : "status",
      turns: shown,
      recent_tools: tools(Math.max(rows.at(-1)?.at ?? since - 1, since - 1), now),
      status: view.status,
      title: view.title,
      unread: one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?`, target.id, now)!
        .n,
      truncated,
    }
    this.auditPeek(actor, me, target, shown.length, size())
    return result
  }

  /** who peeked an endpoint, newest first: its own, or one the actor has authority over */
  peekWho(actor: ScopeActor, params: { endpoint?: string }): { peeked_by: PeekSeen[] } {
    const me = this.actorRow(actor)
    if (params?.endpoint === undefined && me.kind !== "agent") throw new RelayError("invalid_params", "the human names the endpoint")
    const target = params?.endpoint === undefined ? me : this.peekTarget(params.endpoint)
    const allowed = target.id === me.id || (me.kind === "agent" ? this.authority(me, target) : this.atTerminal(actor) || this.mayMessage(me, target, true))
    if (!allowed) throw unreachable(params.endpoint)
    return { peeked_by: this.peekedBy(target.id, PEEK.whoKeep) }
  }

  /** whether `process` is a key of the harness process that holds `endpoint`, the only one whose hooks post its digest turns */
  hookOwns(endpoint: string, process: string | undefined): boolean {
    const row = this.byId(endpoint)
    return process !== undefined && row?.process != null && sameHarness(row.process, process)
  }

  /** an endpoint's own peek level and the last few who peeked it; local only, never mirrored */
  peekState(endpoint: string): PeekState {
    const row = this.mustEndpoint(endpoint)
    return { peek: row.peek ?? null, peeked_by: this.peekedBy(row.id, PEEK.stateKeep) }
  }

  protected dropPeek(endpoint: string): void {
    this.sql.all(`UPDATE endpoints SET peek = NULL WHERE id = ?`, endpoint)
    this.sql.all(`DELETE FROM peek_turns WHERE endpoint = ?`, endpoint)
  }

  private peekedBy(endpoint: string, limit: number): PeekSeen[] {
    return this.sql
      .all<{ at: number; detail: string }>(`SELECT at, detail FROM audit WHERE event = 'peek' AND endpoint = ? ORDER BY id DESC LIMIT ?`, endpoint, limit)
      .map((row) => {
        const detail = JSON.parse(row.detail) as { by?: string; auth?: string; turns?: number }
        return { at: iso(row.at)!, by: detail.by ?? "", auth: detail.auth ?? "", turns: detail.turns ?? 0 }
      })
  }

  /** a local agent endpoint by address, else not_found */
  private peekTarget(address: unknown): EndpointRow {
    if (typeof address !== "string" || !address.trim()) throw new RelayError("invalid_params", "endpoint is an address")
    const row = this.lookup(address)
    if (row?.kind !== "agent" || !this.localRow(row)) throw unreachable(address)
    return row
  }

  private mayPeek(me: EndpointRow, target: EndpointRow, tty: boolean): boolean {
    if (target.kind !== "agent" || !this.localRow(target)) return false
    if (target.id === me.id || (me.kind === "human" && tty)) return true
    if (target.peek === null) return false
    return me.kind === "human" ? this.mayMessage(me, target, true) : this.mayMessage(me, target) || this.authority(me, target)
  }

  /** whether a list or peers row shows `peekable` to `me`: its peek is on and `me` may peek it */
  private peekableBy(me: EndpointRow, row: EndpointRow, unverified: boolean): boolean {
    return row.peek !== null && row.peek !== undefined && this.mayPeek(me, row, me.kind === "human" && !unverified)
  }

  // scopes

  /** an endpoint's scope: the actor's own, one it has authority over, or any for the human; else not_found */
  scopeView(actor: ScopeActor, endpoint?: string): ScopeView {
    const me = this.actorRow(actor)
    if (endpoint === undefined && me.kind !== "agent") throw new RelayError("invalid_params", "the human has no scope; name an endpoint")
    const target = endpoint === undefined ? me : this.resolve(endpoint)
    const hidden = me.kind === "agent" ? target.id !== me.id && !this.authority(me, target) : !this.atTerminal(actor) && !this.mayMessage(me, target, true)
    if (target.kind !== "agent" || !this.localRow(target) || hidden) {
      throw unreachable(endpoint)
    }
    return this.scopeViewOf(target, me)
  }

  /**
   * Without `endpoint` (or naming the actor), the actor's own rules per given direction; a plain shell may only tighten them. With an endpoint the
   * actor has authority over, the cap the actor set on it per direction: selectors new to that cap widen it (stored `via` the actor and clipped
   * to its reach), `open` lifts it.
   */
  rulesSet(actor: ScopeActor, params: { endpoint?: string; in?: string[]; out?: string[]; scope?: ScopePreset; allow?: string[] }): ScopeView {
    const me = this.actorRow(actor)
    this.needTerminal(actor, me, params?.endpoint)
    const changes = expandRules(this.ruleParams(params ?? {}), this.defaults().symmetric)
    const dirs = Object.keys(changes) as ScopeDirection[]
    if (!dirs.length) throw new RelayError("invalid_params", "set in, out, scope or allow")
    const target = params.endpoint === undefined ? me : this.scopeTarget(me, params.endpoint)
    for (const dir of dirs) this.needGroups(me, changes[dir])
    return this.scopeTx(() => {
      if (target.id === me.id) {
        if (me.kind !== "agent") throw new RelayError("invalid_params", "the human has no rules of its own; name an endpoint")
        const rules = json<ScopeRules>(me.rules, {})
        const wider = dirs.filter((dir) => !narrower(changes[dir], rules[dir]) || this.rebindsRule(rules, dir, changes[dir]))
        if (wider.length && this.narrowOnly(actor))
          throw this.scopeRefused(actor, me, { target: this.address(me), dir: wider[0], reason: "narrow only" }, "this connection may only tighten the rules")
        for (const dir of dirs) {
          const before = rules[dir]
          const next = changes[dir]
          this.setRule(rules, dir, next)
          this.audit(wider.includes(dir) ? "scope_widen" : "scope_narrow", me.id, null, {
            ...this.actorDetail(actor, me),
            target: this.address(me),
            dir,
            before: before ?? null,
            after: next ?? null,
          })
        }
        this.sql.all(`UPDATE endpoints SET rules = ? WHERE id = ?`, Object.keys(rules).length ? JSON.stringify(rules) : null, me.id)
        return this.scopeViewOf(this.byId(me.id)!, me)
      }
      if (!this.authority(me, target))
        throw this.scopeRefused(actor, me, { target: this.address(target), reason: "no authority" }, `no authority over ${this.address(target)}`)
      const caps = this.capsOf(target)
      const by = me.kind === "human" ? "human" : me.id
      const prev = (dir: ScopeDirection) => caps.caps.find((cap) => cap.dir === dir && cap.by === by)
      const widens = (dir: ScopeDirection) => {
        const cap = prev(dir)
        const next = changes[dir]
        return cap !== undefined && (!next || next.some((sel) => !cap.sels.some((entry) => entry.sel === sel && this.rebound(entry) === entry)))
      }
      if (this.narrowOnly(actor) && dirs.some(widens))
        throw this.scopeRefused(actor, me, { target: this.address(target), reason: "narrow only" }, "this connection may only narrow")
      for (const dir of dirs) {
        const cap = prev(dir)
        const next = changes[dir]
        const detail = { ...this.actorDetail(actor, me), target: this.address(target), dir }
        if (!next) {
          if (!cap) continue
          caps.caps = caps.caps.filter((c) => c !== cap)
          this.audit("scope_lift", target.id, null, { ...detail, before: cap.sels.map((e) => e.sel), after: null })
        } else if (!cap) {
          caps.caps.push({ id: capId(), dir, by, sels: next.map((sel) => this.entry(sel)) })
          this.audit("scope_narrow", target.id, null, { ...detail, before: null, after: next })
        } else {
          const before = cap.sels.map((e) => e.sel)
          const added = next.filter((sel) => !before.includes(sel))
          cap.sels = next.map((sel) => this.rebound(cap.sels.find((entry) => entry.sel === sel)) ?? this.entry(sel, by))
          this.audit(added.length ? "scope_widen" : "scope_narrow", target.id, null, {
            ...detail,
            ...(added.length ? { via: this.address(me), added } : {}),
            before,
            after: next,
          })
        }
      }
      this.saveCaps(target.id, caps)
      return this.scopeViewOf(this.byId(target.id)!, me)
    })
  }

  /**
   * An allowance for `endpoint`, put into each cap of the direction the actor may loosen (stored caps get the entry, group and inherited caps an allowance),
   * stored `via` the actor and clipped to the actor's reach. A selector is clipped when it matches some endpoint and none the actor reaches;
   * nothing added is `scope_refused`.
   */
  rulesWiden(actor: ScopeActor, params: { endpoint: string; in?: string[]; out?: string[] }): ScopeChange {
    const me = this.actorRow(actor)
    this.needTerminal(actor, me, params?.endpoint)
    const lists = this.ruleParams({ in: params?.in, out: params?.out })
    if (!lists.in?.length && !lists.out?.length) throw new RelayError("invalid_params", "widen takes in or out selectors")
    const target = this.scopeTarget(me, params.endpoint)
    this.needGroups(me, [...(lists.in ?? []), ...(lists.out ?? [])])
    const detail = { target: this.address(target) }
    if (this.narrowOnly(actor)) throw this.scopeRefused(actor, me, { ...detail, reason: "narrow only" }, "widening needs an authenticated session")
    if (!this.authority(me, target)) throw this.scopeRefused(actor, me, { ...detail, reason: "no authority" }, `no authority over ${this.address(target)}`)
    return this.scopeTx(() => {
      const change = this.allowInto(me, target, lists, { ...this.actorDetail(actor, me), via: this.address(me), ...detail })
      if (!change.added.length) {
        throw this.scopeRefused(
          actor,
          me,
          { ...detail, clipped: change.clipped, reason: "clipped" },
          `nothing to widen: ${change.clipped.join(", ")} clipped to what ${this.address(me)} reaches, or no cap it may loosen`,
        )
      }
      this.widenBack(actor, me, target, lists, change)
      return change
    })
  }

  /** the grant issuer's messages to the endpoint that spent it, sent since the grant, that it read, all but those among `unapplied`, oldest first */
  private readSteers(grant: GrantRow, spender: EndpointRow, unapplied: string[]): { id: string; acked_at: number; deferred_ack: number | null }[] {
    return this.sql.all<{ id: string; acked_at: number; deferred_ack: number | null }>(
      `SELECT m.id, d.acked_at, d.deferred_ack FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint = ? AND m.from_ep = ? AND m.created_at >= ? AND d.acked_at IS NOT NULL
       ${unapplied.length ? `AND m.id NOT IN (SELECT value FROM json_each(?))` : ""} ORDER BY d.seq LIMIT ?`,
      spender.id,
      grant.issuer,
      grant.created_at,
      ...(unapplied.length ? [JSON.stringify(unapplied)] : []),
      LIMITS.inboxPage,
    )
  }

  /**
   * a message needs both ends: for each `ep:` selector `widen` added on `target`, the other end's side is widened to admit `target` too when
   * `me` has authority over it, audited as its own widening; when that side still refuses, the change names it and the command that would fix it.
   * An end `me` does not find gets that hint unchecked, so it tells a hidden endpoint from a missing one no more than the send would
   */
  private widenBack(actor: ScopeActor, me: EndpointRow, target: EndpointRow, lists: Partial<Record<ScopeDirection, string[]>>, change: ScopeChange): void {
    for (const dir of ["out", "in"] as const) {
      const other = dir === "out" ? "in" : "out"
      for (const sel of lists[dir] ?? []) {
        if (!sel.startsWith("ep:") || !change.added.includes(sel)) continue
        const peer = this.byHandle(sel.slice(3))
        const back = [`ep:${target.handle}`]
        const fix = (address: string) => `${CLI_NAME} rules widen ${address} --${other} ${back[0]}`
        if (peer?.id === target.id) continue
        if (peer?.kind !== "agent" || !this.localRow(peer) || (me.kind === "agent" && !this.discovers(me, peer))) {
          const address = `${this.user}/${sel.slice(3)}`
          change.refused ??= []
          change.refused.push({ endpoint: address, dir: other, fix: fix(address), unseen: true })
          continue
        }
        const refuses = () => {
          const [from, to] = dir === "out" ? [target, peer] : [peer, target]
          const decision = this.decide(this.scopeWorld(), this.byId(from.id)!, this.byId(to.id)!)
          return !decision.allowed && decision.dir === other
        }
        if (!refuses()) continue
        if (this.authority(me, peer)) {
          const added = this.allowInto(
            me,
            peer,
            { [other]: back },
            { ...this.actorDetail(actor, me), via: this.address(me), target: this.address(peer), mirror: this.address(target) },
          ).added
          if (added.length) {
            change.mirrored ??= []
            change.mirrored.push({ endpoint: this.address(peer), dir: other, added })
          }
          if (!refuses()) continue
        }
        change.refused ??= []
        change.refused.push({ endpoint: this.address(peer), dir: other, fix: fix(this.address(peer)) })
      }
    }
  }

  /**
   * puts `lists` into each cap of `target`'s that `me` may loosen, `via` `me`, saving and auditing what it added. With `member`, the allowance a
   * membership of that group gives: kept out of the group's own rules, never clipped at set time (clipping runs live), and taken when the member leaves
   */
  private allowInto(
    me: EndpointRow,
    target: EndpointRow,
    lists: Partial<Record<ScopeDirection, string[]>>,
    detail: Record<string, unknown>,
    member?: string,
  ): ScopeChange {
    const world = this.scopeWorld()
    const node = world.node(target.id)!
    const candidates = member === undefined ? this.agentRows().map((row) => world.node(row.id)!) : []
    const via = me.kind === "human" ? "human" : me.id
    const caps = this.capsOf(target)
    const change: ScopeChange = { added: [], clipped: [] }
    const audits: Record<string, unknown>[] = []
    for (const dir of ["in", "out"] as const) {
      const sels = lists[dir]
      if (!sels?.length) continue
      const stored = caps.caps.filter((cap) => cap.dir === dir && this.mayLoosen(me, target, { by: cap.by }))
      const groups = node.groups.filter(
        (group) => group[dir] && group.name !== member && this.mayLoosen(me, target, { by: `group:${group.name}`, owner: group.owner }),
      )
      const inherited = node.caps.caps.some((cap) => cap.dir === dir && cap.by === "inherited") ? [`inherited:${dir}`] : []
      const added: string[] = []
      const cut: string[] = []
      const snapshot = () =>
        Object.fromEntries([
          ...stored.map((cap) => [cap.id, cap.sels.map((entry) => entry.sel)]),
          ...groups.map((group) => [
            groupCapKey(group.name, dir),
            [...group[dir]!, ...(caps.allow[groupCapKey(group.name, dir)] ?? [])].map((entry) => entry.sel),
          ]),
          ...inherited.map((key) => [key, ["*", ...(caps.allow[key] ?? []).map((entry) => entry.sel)]]),
        ])
      const before = snapshot()
      for (const sel of sels) {
        if (!stored.length && !groups.length && !inherited.length) cut.push(sel)
        else if (via !== "human" && clipped(world, via, sel, node, dir, candidates)) cut.push(sel)
        else {
          const put = (list: ScopeEntry[]) => {
            const at = list.findIndex((e) => e.sel === sel && e.via === via)
            if (at < 0) list.push({ ...this.entry(sel, via), ...(member !== undefined ? { member: true as const } : {}) })
            else {
              const { member: wasMember, ...kept } = this.rebound(list[at])!
              list[at] = member === undefined || !wasMember ? kept : { ...kept, member: true as const }
            }
          }
          for (const cap of stored) put(cap.sels)
          for (const key of [...groups.map((group) => groupCapKey(group.name, dir)), ...inherited]) {
            const sels = caps.allow[key] ?? []
            caps.allow[key] = sels
            put(sels)
          }
          added.push(sel)
        }
      }
      change.added.push(...added)
      change.clipped.push(...cut)
      if (added.length || member === undefined) audits.push({ dir, added, clipped: cut, before, after: snapshot() })
    }
    if (!change.added.length) return change
    this.saveCaps(target.id, caps)
    for (const row of audits) this.audit("scope_widen", target.id, null, { ...detail, ...row })
    return change
  }

  /** removes a stored cap the actor may loosen */
  rulesLift(actor: ScopeActor, params: { endpoint: string; cap: string }): ScopeView {
    const me = this.actorRow(actor)
    this.needTerminal(actor, me, params?.endpoint)
    const target = this.scopeTarget(me, params?.endpoint)
    const detail = { target: this.address(target) }
    if (this.narrowOnly(actor)) throw this.scopeRefused(actor, me, { ...detail, reason: "narrow only" }, "lifting a cap needs an authenticated session")
    if (!this.authority(me, target)) throw this.scopeRefused(actor, me, { ...detail, reason: "no authority" }, `no authority over ${this.address(target)}`)
    return this.scopeTx(() => {
      const caps = this.capsOf(target)
      if (typeof params.cap === "string" && /^inherited:(in|out)$/.test(params.cap)) {
        if (!this.atTerminal(actor))
          throw this.scopeRefused(actor, me, { ...detail, reason: "human only" }, "only the human at a terminal lifts an inherited cap")
        const derived = this.scopeNode(target).caps.caps.find((c) => c.by === "inherited" && c.id === params.cap)
        if (!derived) throw new RelayError("not_found", `no cap ${params.cap} on ${this.address(target)}`)
        caps.lifted = [...(caps.lifted ?? []), derived.dir]
        delete caps.allow[derived.id]
        this.saveCaps(target.id, caps)
        this.audit("scope_lift", target.id, null, {
          ...this.actorDetail(actor, me),
          ...detail,
          dir: derived.dir,
          before: [`inherited from ${this.addressOf(derived.sels[0]!.via!)}`],
          after: null,
        })
        return this.scopeViewOf(this.byId(target.id)!, me)
      }
      const cap = caps.caps.find((c) => c.id === params.cap)
      if (!cap) {
        if (typeof params.cap === "string" && /^(group|policy):/.test(params.cap))
          throw this.scopeRefused(
            actor,
            me,
            { ...detail, reason: "not a stored cap" },
            "a group cap goes with the membership, a policy cap with the policy file",
          )
        throw new RelayError("not_found", `no cap ${String(params.cap)} on ${this.address(target)}`)
      }
      if (!this.mayLoosen(me, target, { by: cap.by }))
        throw this.scopeRefused(actor, me, { ...detail, dir: cap.dir, reason: "set above" }, `${cap.id} was set above ${this.address(me)}`)
      caps.caps = caps.caps.filter((c) => c !== cap)
      this.saveCaps(target.id, caps)
      this.audit("scope_lift", target.id, null, { ...this.actorDetail(actor, me), ...detail, dir: cap.dir, before: cap.sels.map((e) => e.sel), after: null })
      return this.scopeViewOf(this.byId(target.id)!, me)
    })
  }

  /**
   * a `krt_` grant placing a claim under `under` (the actor or its descendant) with caps by the actor and groups; stored hashed. A plain shell's
   * grant keeps the policy's child default preset on top of its caps. A `spawn` grant also gets a steer key, returned with the actor's address
   */
  grant(
    actor: ScopeActor,
    params: {
      name?: string
      labels?: Record<string, string>
      title?: string
      under?: string
      scope?: ScopePreset
      in?: string[]
      out?: string[]
      allow?: string[]
      groups?: string[]
      ttl_s?: number
      bind_process?: string
      peek?: PeekLevel
      spawn?: boolean
      no_push?: boolean
      prompt?: string
      objective?: unknown
    },
  ): { token: string; env: Record<string, string>; steer?: { key: string; parent: string } } {
    const me = this.actorRow(actor)
    const p = params ?? {}
    this.needTerminal(actor, me, p.under)
    if (me.kind !== "agent" && p.under === undefined) throw new RelayError("invalid_params", "the human names the endpoint to grant under")
    const under = p.under === undefined ? me : this.scopeTarget(me, p.under)
    if (under.kind !== "agent" || (me.kind === "agent" && under.id !== me.id && !this.ancestorsOf(under).includes(me.id))) throw unreachable(p.under)
    const name = cleanText(p.name, "name", 63)
    if (name !== null && !validHandle(name)) throw new RelayError("invalid_params", `name ${JSON.stringify(name)} is not a valid handle`)
    if (name && this.aliasTarget(name)) throw new RelayError("invalid_params", `${name} is reserved: pick another name`)
    const labels = cleanLabels(p.labels)
    const leaked = findSecret(JSON.stringify(labels))
    if (leaked) throw this.refuse(me.id, "secret_refused", `the labels look like they carry a credential (${leaked})`)
    const title = oneLine(p.title, "title", 64) || null
    if (title && findSecret(title)) throw this.refuse(me.id, "secret_refused", "the title looks like it carries a credential")
    const ttl = p.ttl_s ?? LIMITS.grantTtlS
    if (!Number.isInteger(ttl) || ttl < 1 || ttl > LIMITS.grantTtlS) throw new RelayError("invalid_params", `ttl_s must be 1 to ${LIMITS.grantTtlS}`)
    const bound = p.bind_process ?? null
    if (bound !== null && (typeof bound !== "string" || !PROCESS_KEY.test(bound)))
      throw new RelayError("invalid_params", "bind_process is a key pid:<pid>:<start time>")
    if (p.peek !== undefined && p.peek !== "local") throw new RelayError("invalid_params", "peek is local")
    if (p.spawn !== undefined && typeof p.spawn !== "boolean") throw new RelayError("invalid_params", "spawn is true or false")
    if (p.no_push !== undefined && typeof p.no_push !== "boolean") throw new RelayError("invalid_params", "no_push is true or false")
    if (p.prompt !== undefined && typeof p.prompt !== "string") throw new RelayError("invalid_params", "prompt is a string")
    const asked = this.objectiveParam(p.objective)
    const objective = actor.kind === "endpoint" && actor.auth === "lineage" && asked !== "false" ? null : asked
    const digested = p.peek === "local" && p.prompt ? digestText(p.prompt) : ""
    const prompt = digested.trim() ? digested : null
    const expanded = expandRules(this.ruleParams(p), this.defaults().symmetric)
    for (const sels of Object.values(expanded)) this.needGroups(me, sels)
    const caps = Object.entries(expanded)
      .filter(([, sels]) => sels)
      .map(([dir, sels]) => ({ dir, sels: sels!.map((sel) => this.entry(sel)) }))
    const childDefault = this.defaults().childDefault
    if (this.narrowOnly(actor) && childDefault !== "open" && childDefault !== "inherit") {
      for (const dir of this.presetDirs()) caps.push({ dir, sels: PRESET_LISTS[childDefault].map((sel) => ({ sel })) })
    }
    const groups: GrantGroup[] = []
    for (const group of groupNames(p.groups, "groups")) {
      const row = this.groupByName(group)
      if (!row || row.policy || !this.seesGroup(me, row)) throw new RelayError("not_found", `no group ${group}`)
      if (me.kind === "agent" && row.owner !== me.id && !this.adminOfGroup(me.id, row))
        throw this.scopeRefused(actor, me, { target: `group:${group}`, reason: "not the owner" }, `only the owner adds to group ${group}`)
      groups.push({ name: row.name, id: this.groupId(row), ...(this.narrowOnly(actor) ? {} : { allow: true as const }) })
    }
    const token = `krt_${randomHex(32)}`
    const steer = p.spawn === true ? steerKey() : null
    const now = this.now()
    this.sql.all(
      `INSERT INTO grants (token_hash, issuer, under, name, labels, title, caps, groups, created_at, expires_at, bound_process, peek, spawn, no_push, prompt, steer, objective, obj_bridge, obj_provider) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      this.hash(token),
      me.id,
      under.id,
      name,
      JSON.stringify(labels),
      title,
      JSON.stringify(caps),
      JSON.stringify(groups),
      now,
      now + ttl * 1000,
      bound,
      p.peek ?? null,
      p.spawn === true ? 1 : null,
      p.no_push === true ? 1 : null,
      prompt,
      steer,
      objective,
      objective && this.objBridge?.target ? JSON.stringify([this.objBridge.target, this.mirrorHolder(me)]) : null,
      objective && this.objExternal?.binding ? JSON.stringify({ ...this.objExternal.binding(), holder: this.mirrorHolder(me) }) : null,
    )
    this.audit("scope_grant", under.id, null, {
      ...this.actorDetail(actor, me),
      target: this.address(under),
      ...(name !== null ? { name } : {}),
      caps: caps.map((cap) => ({ dir: cap.dir, sels: cap.sels.map((entry) => entry.sel) })),
      groups: groups.map((group) => group.name),
      expires_at: iso(now + ttl * 1000),
      ...(bound !== null ? { bound: true } : {}),
      ...(p.peek ? { peek: p.peek } : {}),
      ...(p.spawn === true ? { spawn: true } : {}),
      ...(p.no_push === true ? { no_push: true } : {}),
      ...(prompt ? { prompt: true } : {}),
    })
    return { token, env: { SCP_GRANT: token, ...(name ? { SCP_NAME: name } : {}) }, ...(steer ? { steer: { key: steer, parent: this.address(me) } } : {}) }
  }

  /**
   * the harness a spawn ran with `grant` exited with `code`: the endpoint that spent the grant is done (`exited <code>`, its last note after)
   * and its hook presence ends, as at a session_end; a grant no one spent is revoked. Either way the actor gets the handback, the worker's
   * `output` (its last terminal output) framed with the exit as one unread message ({@link handback}), naming as not applied the `unapplied`
   * steers spawn took ({@link spawnSteers}) but could not hand the worker, and the tail of its `stderr` when it never joined, exited
   * non-zero or left no output. A harness that never `started` (its spawn reported why) hands nothing back. The grant's issuer or an ancestor of that endpoint only, and only for a spawn grant
   */
  spawnExit(
    actor: ScopeActor,
    params: {
      grant: string
      code: number
      output?: string
      stderr?: string
      unapplied?: string[]
      exits?: number[]
      started?: boolean
      run?: number
      reply_to?: string
    },
  ): { joined: boolean; name: string | null; endpoint: EndpointView | null; handback: string | null; spawner: string } {
    const p = params ?? ({} as typeof params)
    if (typeof p.grant !== "string" || !GRANT_TOKEN.test(p.grant)) throw new RelayError("invalid_params", "grant is a krt_ token")
    if (!Number.isInteger(p.code) || p.code < 0 || p.code > 255) throw new RelayError("invalid_params", "code is an exit code, 0 to 255")
    const run = p.run === undefined || p.run === null ? 1 : p.run
    if (!Number.isInteger(run) || run < 1) throw new RelayError("invalid_params", "run is a whole number from 1")
    if (p.reply_to !== undefined && p.reply_to !== null && typeof p.reply_to !== "string") throw new RelayError("invalid_params", "reply_to is a message id")
    if (p.output !== undefined && p.output !== null && typeof p.output !== "string") throw new RelayError("invalid_params", "output is a string")
    if (p.stderr !== undefined && p.stderr !== null && typeof p.stderr !== "string") throw new RelayError("invalid_params", "stderr is a string")
    if (p.started !== undefined && p.started !== null && typeof p.started !== "boolean") throw new RelayError("invalid_params", "started is a boolean")
    const unapplied = p.unapplied === undefined || p.unapplied === null ? [] : p.unapplied
    if (!Array.isArray(unapplied) || unapplied.length > LIMITS.inboxPage || unapplied.some((id) => typeof id !== "string"))
      throw new RelayError("invalid_params", "unapplied is a list of message ids")
    const exitTimes = p.exits === undefined || p.exits === null ? [] : p.exits
    if (!Array.isArray(exitTimes) || exitTimes.length > 8 || exitTimes.some((at) => !Number.isInteger(at)))
      throw new RelayError("invalid_params", "exits is a list of times in ms")
    const output = typeof p.output === "string" ? handbackOutput(p.output) : ""
    const stderr = typeof p.stderr === "string" ? handbackOutput(p.stderr, false, 2 * LIMITS.stderrBytes) : ""
    const me = this.actorRow(actor)
    return this.tx(() => {
      const { grant, spender } = this.spawnGrant(me, p.grant)
      if (grant.spawn !== 1) throw new RelayError("not_found", "no such spawn grant")
      const now = this.now()
      const spawner = this.byId(grant.issuer) ?? me
      if (!spender && run > 1) return { joined: false, name: grant.name, endpoint: null, handback: null, spawner: spawner.id }
      if (!spender) {
        this.sql.all(`UPDATE grants SET revoked_at = COALESCE(revoked_at, ?) WHERE token_hash = ?`, now, grant.token_hash)
        const lost = this.sql.all(`DELETE FROM deliveries WHERE endpoint = ? RETURNING seq`, pendingKey(grant.token_hash)).length
        const handback = p.started === false ? null : this.handback(spawner, grant, undefined, p.code, output, [], lost, [], stderr)
        this.audit("spawn_exit", me.id, handback, { by: this.address(me), code: p.code, joined: false, handback })
        return { joined: false, name: grant.name, endpoint: null, handback, spawner: spawner.id }
      }
      const note = [`exited ${p.code}`, spender.status_note].filter(Boolean).join("; ").slice(0, LIMITS.noteChars)
      this.sql.all(
        `UPDATE endpoints SET ${RESET_REPORTS}, status_state = 'done', status_note = ?, hook_seen = NULL, hook_ended = ?, session = CASE WHEN connections = 0 THEN NULL ELSE session END,
         wake = CASE WHEN wakers = 0 AND NOT ${BROKER_WAKE_SQL} THEN NULL ELSE wake END WHERE id = ?`,
        note,
        now,
        spender.id,
      )
      const exits = (exitTimes as number[]).map((at) => Math.min(Math.max(at, grant.created_at), now)).sort((a, b) => a - b)
      const handback =
        run === 1
          ? this.handback(spawner, grant, spender, p.code, output, unapplied as string[], 0, exits, stderr)
          : this.runHandback(spawner, grant, spender, run, p.code, output, stderr, typeof p.reply_to === "string" ? p.reply_to : undefined)
      if (run === 1 && handback) this.sql.all(`UPDATE grants SET run = 1 WHERE token_hash = ? AND run IS NULL`, grant.token_hash)
      this.audit("spawn_exit", spender.id, handback, { by: this.address(me), code: p.code, handback, ...(run > 1 ? { run } : {}) })
      return { joined: true, name: grant.name, endpoint: this.whoami(spender.id), handback, spawner: spawner.id }
    })
  }

  /** a spawn grant by its token and the endpoint that spent it, for its issuer or an ancestor of that endpoint */
  private spawnGrant(me: EndpointRow, token: string): { grant: GrantRow; spender: EndpointRow | undefined } {
    const grant = one<GrantRow>(this.sql, `SELECT * FROM grants WHERE token_hash = ?`, this.hash(token))
    if (!grant) throw new RelayError("not_found", "no such grant")
    const spender = grant.used_by === null ? undefined : this.byId(grant.used_by)
    if (grant.issuer !== me.id && !(spender && this.ancestorsOf(spender).includes(me.id)))
      throw new RelayError("unauthorized", "only the grant's issuer ends its spawn")
    if (spender && grant.revoked_at !== null) throw new RelayError("unauthorized", "the grant was revoked: a new spawn holds its endpoint")
    return { grant, spender }
  }

  /** the grant issuer's messages to the endpoint that spent it, sent since the grant, unread or among `ids`, oldest first */
  private steersOf(grant: GrantRow, spender: EndpointRow, now: number, ids: string[] = []): (MessageRow & { seq: number })[] {
    return this.sql.all<MessageRow & { seq: number }>(
      `SELECT m.*, d.seq AS seq FROM deliveries d JOIN messages m ON m.id = d.message_id
       WHERE d.endpoint = ? AND m.from_ep = ? AND d.expires_at > ? AND m.created_at >= ?
       AND (d.acked_at IS NULL OR m.id IN (SELECT value FROM json_each(?))) ORDER BY d.seq LIMIT ?`,
      spender.id,
      grant.issuer,
      now,
      grant.created_at,
      JSON.stringify(ids),
      LIMITS.inboxPage,
    )
  }

  /**
   * a `swarm spawn` whose worker exited: the harness session id the worker's hooks reported, which a resume takes, the transcript they named
   * with it, and the grant issuer's unread messages to it, as the worker would have been shown them. With `take` and a session, those are
   * marked read, for spawn to hand them to the resumed session itself, and the exited worker's hook presence ends, so the resumed session's
   * MCP shim re-claims its endpoint with the grant it spent. The grant's issuer or an ancestor of that endpoint only
   */
  spawnSteers(
    actor: ScopeActor,
    params: { grant: string; take?: boolean },
  ): { session: string | null; steers: Envelope[]; transcript: string | null; joined: boolean } {
    const p = params ?? ({} as typeof params)
    if (typeof p.grant !== "string" || !GRANT_TOKEN.test(p.grant)) throw new RelayError("invalid_params", "grant is a krt_ token")
    const me = this.actorRow(actor)
    return this.tx(() => {
      const { grant, spender } = this.spawnGrant(me, p.grant)
      if (!spender) return { session: null, steers: [], transcript: null, joined: false }
      const now = this.now()
      const rows = this.steersOf(grant, spender, now)
      const steers = rows.map((row) => this.envelope(row, row.seq))
      if (p.take === true && spender.harness_session && rows.length) {
        this.sql.all(`UPDATE endpoints SET hook_seen = NULL WHERE id = ?`, spender.id)
        this.sql.all(
          `UPDATE deliveries SET acked_at = ? WHERE seq IN (SELECT value FROM json_each(?)) AND acked_at IS NULL`,
          now,
          JSON.stringify(rows.map((row) => row.seq)),
        )
        this.audit("ack", spender.id, null, { count: rows.length, by: this.address(me) })
      }
      return { session: spender.harness_session, steers, transcript: spender.harness_session ? spender.harness_transcript : null, joined: true }
    })
  }

  spawnVia(
    endpoint: string,
    params: { name?: unknown; runner?: unknown; address?: unknown; machine?: unknown; ref?: unknown; attach?: unknown },
  ): { recorded: true } {
    const me = this.mustEndpoint(endpoint)
    if (me.kind !== "agent" || !this.localRow(me)) throw new RelayError("unauthorized", "only the spawning agent records a runner")
    if (typeof params.name !== "string" || !validHandle(params.name) || typeof params.runner !== "string" || !RUNNER_NAME.test(params.runner))
      throw new RelayError("invalid_params", "a via record needs a worker name and runner name")
    const hasAddress = params.address !== undefined || params.machine !== undefined
    const reply = runnerReply(JSON.stringify({ ...params, ...(hasAddress ? {} : { address: `me/unknown/${params.name}`, machine: "unknown" }) }), params.name)
    if (!reply) throw new RelayError("invalid_params", "invalid runner reply")
    const previous = one<ViaRecord>(this.sql, `SELECT * FROM spawn_via WHERE spawner = ? AND name = ?`, me.id, params.name)
    this.sql.all(
      `INSERT OR REPLACE INTO spawn_via (spawner, name, runner, address, machine, ref, attach, created_at, ended_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, NULL)`,
      me.id,
      params.name,
      params.runner,
      hasAddress ? viaKey(`${reply.machine}/${params.name}`) : null,
      hasAddress ? reply.machine : null,
      reply.ref ?? null,
      reply.attach ?? null,
      Math.max(this.now(), (previous?.created_at ?? 0) + 1),
    )
    return { recorded: true }
  }

  viaRecords(): ViaRecord[] {
    return this.sql.all<ViaRecord>(`SELECT * FROM spawn_via ORDER BY created_at DESC`)
  }

  private viaOwned(row: EndpointRow, record: ViaRecord): boolean {
    const parent = this.linkedParent(row)
    return !this.localRow(row) && parent !== null && this.lookup(parent)?.id === record.spawner
  }

  private viaFor(row: EndpointRow): ViaRecord | undefined {
    const remote = this.remoteKey(row)
    return remote === null ? undefined : this.viaAt(viaKey(remote)).find((r) => this.viaOwned(row, r))
  }

  /** `<machine>/<handle>` of a row of another machine of this account, null for any other row */
  protected remoteKey(_row: EndpointRow): string | null {
    return null
  }

  /** the spawn_via records of `address`, newest first; a read pass reads the table once */
  private viaAt(address: string): ViaRecord[] {
    const memo = this.passMemo
    if (!memo) return this.sql.all<ViaRecord>(`SELECT * FROM spawn_via WHERE address = ? ORDER BY created_at DESC`, address)
    if (!memo.via) {
      const via = new Map<string, ViaRecord[]>()
      for (const record of this.viaRecords()) if (record.address !== null) via.set(record.address, [...(via.get(record.address) ?? []), record])
      if (this.passMemo === memo) memo.via = via
      return via.get(address) ?? []
    }
    return memo.via.get(address) ?? []
  }

  viaRecordFor(address: string): ViaRecord | undefined {
    const row = this.lookup(address)
    return row ? this.viaFor(row) : undefined
  }

  private viaAuthority(actor: ScopeActor, me: EndpointRow, record: ViaRecord): boolean {
    const spawner = this.byId(record.spawner)
    return (actor.kind === "human" && actor.tty) || me.id === record.spawner || !!(spawner && this.ancestorsOf(spawner).includes(me.id))
  }

  endVia(actor: ScopeActor, params: { endpoint: unknown }): { record: ViaRecord; endpoint?: EndpointView } | undefined {
    const me = this.actorRow(actor)
    if (typeof params.endpoint !== "string") throw new RelayError("invalid_params", "endpoint is an address or worker name")
    const target = this.lookup(params.endpoint)
    if (target && this.localRow(target)) return undefined
    const matches = this.viaRecords().filter(
      (r) =>
        r.address === params.endpoint ||
        (!!target && !!r.address && this.lookup(r.address)?.id === target.id) ||
        r.name === params.endpoint ||
        stripLocal(params.endpoint as string) === r.name,
    )
    if (!matches.length) return undefined
    const allowed = matches.filter((r) => this.viaAuthority(actor, me, r))
    if (!allowed.length) {
      const visible = matches.some((record) => {
        const worker = record.address ? this.lookup(record.address) : target
        return worker && this.discovers(me, worker)
      })
      if (me.kind === "agent" && !visible) throw unreachable(params.endpoint)
      throw new RelayError("unauthorized", "only the spawner, its ancestor or the human at a terminal ends a via worker")
    }
    const workers = (record: ViaRecord): EndpointRow[] => {
      const resolved = record.address ? this.lookup(record.address) : target
      if (record.address || target) return resolved ? [resolved] : []
      return this.sql
        .all<EndpointRow>(`SELECT * FROM endpoints WHERE kind = 'agent'`)
        .filter((row) => this.viaOwned(row, record) && this.discovers(me, row) && this.ownMemberRow(row) && this.address(row).split("/").at(-1) === record.name)
    }
    const tied = allowed.filter((record) => workers(record).some((worker) => this.viaOwned(worker, record)))
    const remaining = tied.length ? tied : allowed
    if (remaining.length !== 1) throw new RelayError("invalid_params", "ambiguous via worker: name its full address")
    const record = remaining[0]!
    const candidates = workers(record)
    if (candidates.length > 1) throw new RelayError("invalid_params", "ambiguous via worker: record its full address")
    const named = (row: EndpointRow) => !this.localRow(row) && this.ownMemberRow(row) && this.address(row).split("/").at(-1) === record.name
    const elsewhere =
      record.address || target || candidates.length
        ? undefined
        : this.sql.all<EndpointRow>(`SELECT * FROM endpoints WHERE kind = 'agent'`).find((row) => named(row) && !this.viaOwned(row, record))
    const worker = candidates[0] ?? elsewhere
    if (worker && !this.viaOwned(worker, record)) {
      if (me.kind === "agent" && !this.discovers(me, worker)) throw unreachable(params.endpoint)
      throw new RelayError("unauthorized", "the worker is not under this runner's spawner")
    }
    return this.tx(() => {
      this.sql.all(`UPDATE spawn_via SET ended_at = COALESCE(ended_at, ?) WHERE spawner = ? AND name = ?`, this.now(), record.spawner, record.name)
      this.audit("spawn_end", worker?.id ?? record.spawner, null, {
        by: this.address(me),
        target: record.address ?? record.name,
        held: false,
        runner: record.runner,
      })
      return { record, ...(worker ? { endpoint: this.view(worker) } : {}) }
    })
  }

  viaPeek(actor: ScopeActor, endpoint: unknown): EndpointView | undefined {
    const me = this.actorRow(actor)
    const row = typeof endpoint === "string" ? this.lookup(endpoint) : undefined
    if (!row || !this.viaFor(row)) return undefined
    if (!(actor.kind === "human" && actor.tty) && !this.discovers(me, row)) throw unreachable(endpoint)
    return this.view(row)
  }

  /**
   * the worker `endpoint`'s spawn no longer holds it: its latest spawn grant records the end, its `spawn-resume` wake and durable ref clear,
   * and a hibernation by {@link SPAWN_PROVIDER} clears, so no message resumes it again; a message after the end queues as for any offline
   * agent. The broker closes the connections waking it. The issuer of its spawn grant, an ancestor of the worker, or the human at a terminal;
   * audited `spawn_end {by, target, held}`, `held` whether a spawn held it or a durable one had it hibernated
   */
  spawnEnd(actor: ScopeActor, params: { endpoint: unknown }): { endpoint: EndpointView; held: boolean } {
    const me = this.actorRow(actor)
    return this.tx(() => {
      const target = this.resolve(params?.endpoint)
      if (target.kind !== "agent" || !this.localRow(target)) throw new RelayError("invalid_params", "only a local agent endpoint is ended")
      const grant = one<GrantRow>(this.sql, `SELECT * FROM grants WHERE used_by = ? AND spawn = 1 ORDER BY created_at DESC, rowid DESC LIMIT 1`, target.id)
      const tty = actor.kind === "human" && actor.tty
      if (!tty && grant?.issuer !== me.id && !this.ancestorsOf(target).includes(me.id)) {
        if (me.kind === "agent" && !this.discovers(me, target)) throw unreachable(params.endpoint)
        throw new RelayError("unauthorized", "only the worker's spawner, an ancestor or the human at a terminal ends it")
      }
      const held = target.wake === "spawn-resume" || target.hold_ref !== null || target.hibernate === SPAWN_PROVIDER
      if (grant) this.sql.all(`UPDATE grants SET ended_at = COALESCE(ended_at, ?) WHERE token_hash = ?`, this.now(), grant.token_hash)
      this.sql.all(`UPDATE endpoints SET wake = CASE WHEN wake = 'spawn-resume' THEN NULL ELSE wake END, hold_ref = NULL WHERE id = ?`, target.id)
      if (target.hibernate === SPAWN_PROVIDER) this.clearHibernation(target.id)
      this.audit("spawn_end", target.id, null, { by: this.address(me), target: this.address(target), held })
      return { endpoint: this.view(this.byId(target.id)!), held }
    })
  }

  /**
   * a spawn's handback to its spawner `me`, the grant's issuer, from the worker (the relay when it never joined): past scopes, pair limits and
   * the judge, since the spawner minted the grant and is the recipient. One per grant (null once sent), in the thread the two last wrote in,
   * else one derived from the grant, naming by short id the spawner's messages the worker read, with when (one a background hook showed only
   * delivered, unless the worker then exited 0: its model had the next request), and those it left unread; its hop follows the worker's
   * causal hop, capped, and a full thread drops it (null). A worker that never joined, exited non-zero or left no output gets its `stderr` last, labelled, its
   * output cut from the front so both stay within ${LIMITS.handbackBytes} bytes
   */
  private handback(
    me: EndpointRow,
    grant: GrantRow,
    spender: EndpointRow | undefined,
    code: number,
    whole: string,
    taken: string[],
    lost = 0,
    exits: number[] = [],
    stderr = "",
  ): string | null {
    if (grant.handback !== null) return null
    const tail = stderr && (!spender || code !== 0 || !whole) ? `${STDERR_LABEL}\n${stderr}` : ""
    const output = tail ? handbackOutput(whole, false, LIMITS.handbackBytes - utf8Bytes(tail) - 2) : whole
    const now = this.now()
    const stable = this.handbackThread(grant)
    const last = spender
      ? one<{ thread: string }>(
          this.sql,
          `SELECT m.thread FROM messages m JOIN deliveries d ON d.message_id = m.id
           WHERE ((m.from_ep = ? AND d.endpoint = ?) OR (m.from_ep = ? AND d.endpoint = ?)) AND m.created_at >= ? ORDER BY m.created_at DESC, d.seq DESC LIMIT 1`,
          spender.id,
          me.id,
          me.id,
          spender.id,
          grant.created_at,
        )
      : undefined
    const full = (thread: string) =>
      Number.isFinite(this.rates.threadMax) &&
      one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM messages WHERE thread = ?`, thread)!.n >= this.rates.threadMax
    const thread = [last?.thread, stable].find((t): t is string => t !== undefined && !full(t))
    if (!thread) return null
    const sent =
      spender !== undefined &&
      one(
        this.sql,
        `SELECT 1 FROM messages m JOIN deliveries d ON d.message_id = m.id WHERE m.from_ep = ? AND d.endpoint = ? AND m.created_at >= ?
         AND NOT EXISTS (SELECT 1 FROM audit a WHERE a.event = 'spawn_exit' AND a.ref = m.id) LIMIT 1`,
        spender.id,
        me.id,
        grant.created_at,
      ) !== undefined
    const exit = `exit ${code}`
    const body = !spender
      ? [
          `worker ${grant.name ? `${grant.name} ` : ""}finished (${exit}), not a relay agent`,
          lost ? `${lost} message${lost === 1 ? "" : "s"} you sent it never reached it: it never joined the relay` : "",
          output,
          tail,
        ]
      : [
          ...(output
            ? [`worker ${this.address(spender)} finished (${exit})`, output]
            : [
                sent
                  ? `worker ${this.address(spender)} exited (${exit}) with no final output`
                  : `worker ${this.address(spender)} exited without replying (${exit})`,
              ]),
          tail,
        ]
    if (spender) {
      const unapplied = this.steersOf(grant, spender, now, taken)
      const steers = [
        ...this.readSteers(grant, spender, taken).map(
          (row) => `your steer ${shortId(row.id)} was ${row.deferred_ack && code !== 0 ? "delivered" : "read"} at ${clock(row.acked_at)}`,
        ),
        ...(unapplied.length ? this.unappliedLines(spender, grant, unapplied, now, exits) : []),
      ]
      if (steers.length) body.push(steers.join("\n"))
      if (spender.wake === "spawn-resume") body.push(heldLine(this.address(spender), spender.hold_ref !== null))
    }
    const causal = spender && spender.last_received_at !== null && spender.last_received_at >= now - LIMITS.causalWindowS * 1000
    const hop = causal ? Math.min((spender.last_received_hop ?? 0) + 1, this.rates.hopMax) : 0
    const { id } = this.post(spender ?? this.byHandle(SYSTEM_HANDLE)!, me, body.filter(Boolean).join("\n\n"), { kind: "message", thread, hop })
    this.sql.all(`UPDATE grants SET handback = ? WHERE token_hash = ?`, id, grant.token_hash)
    return id
  }

  /** the stable thread id a grant's handback falls back to */
  private handbackThread(grant: GrantRow): string {
    return `thr_${grant.created_at.toString(36).padStart(9, "0")}${this.hash(`handback:${grant.token_hash}`).slice(0, 16)}`
  }

  /**
   * a held spawn's handback for its later run `run` (2 and up) to the issuer `me`: one per run, none for a run at or below the last one handed
   * back. From the worker, kind `message`, a reply to `replyTo` when that is the issuer's message to the worker, else to the first handback,
   * in that message's thread (the grant's stable thread without either, none when the thread is full). The body is the first run's without
   * the steer lines
   */
  private runHandback(
    me: EndpointRow,
    grant: GrantRow,
    spender: EndpointRow,
    run: number,
    code: number,
    output: string,
    stderr: string,
    replyTo?: string,
  ): string | null {
    if (!one(this.sql, `UPDATE grants SET run = ? WHERE token_hash = ? AND COALESCE(run, 1) < ? RETURNING token_hash`, run, grant.token_hash, run)) return null
    const full = (thread: string) =>
      Number.isFinite(this.rates.threadMax) &&
      one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM messages WHERE thread = ?`, thread)!.n >= this.rates.threadMax
    const woke =
      replyTo === undefined
        ? undefined
        : one<{ id: string; thread: string }>(
            this.sql,
            `SELECT m.id, m.thread FROM messages m JOIN deliveries d ON d.message_id = m.id WHERE m.id = ? AND m.from_ep = ? AND d.endpoint = ?`,
            replyTo,
            me.id,
            spender.id,
          )
    const first =
      grant.handback === null ? undefined : one<{ id: string; thread: string }>(this.sql, `SELECT id, thread FROM messages WHERE id = ?`, grant.handback)
    const anchor = [woke, first].find((m): m is { id: string; thread: string } => m !== undefined && !full(m.thread))
    const stable = this.handbackThread(grant)
    const thread = anchor?.thread ?? (full(stable) ? undefined : stable)
    if (!thread) return null
    const address = this.address(spender)
    const tail = stderr && (code !== 0 || !output) ? `${STDERR_LABEL}\n${stderr}` : ""
    const kept = tail ? handbackOutput(output, false, LIMITS.handbackBytes - utf8Bytes(tail) - 2) : output
    const body = [
      kept ? `worker ${address} finished (exit ${code})` : `worker ${address} exited without replying (exit ${code})`,
      kept,
      tail,
      spender.wake === "spawn-resume" ? heldLine(address, spender.hold_ref !== null) : "",
    ]
    const now = this.now()
    const causal = spender.last_received_at !== null && spender.last_received_at >= now - LIMITS.causalWindowS * 1000
    const hop = causal ? Math.min((spender.last_received_hop ?? 0) + 1, this.rates.hopMax) : 0
    return this.post(spender, me, body.filter(Boolean).join("\n\n"), { kind: "message", thread, hop, ...(anchor ? { replyTo: anchor.id } : {}) }).id
  }

  /**
   * one line per steer a worker never applied: its text clipped to one line, its short id, and when it arrived: after the worker exited (its
   * last session_end after its last step, else now; with spawn's `exits`, one per run it resumed, the first exit after the steer), or that
   * many seconds before, after the worker's last step before then or before it, unread
   */
  private unappliedLines(spender: EndpointRow, grant: GrantRow, rows: MessageRow[], now: number, exits: number[] = []): string[] {
    const last = (where: string, until: number) =>
      one<{ at: number | null }>(
        this.sql,
        `SELECT MAX(at) AS at FROM activity WHERE endpoint = ? AND agent IS NULL AND at >= ? AND at <= ? AND ${where}`,
        spender.id,
        grant.created_at,
        until,
      )!.at
    const end = last(`kind = 'session_end'`, now)
    const lastStep = last(`kind <> 'session_end'`, now)
    const fallback = end !== null && (lastStep === null || end >= lastStep) ? end : now
    return rows.map((row) => {
      const exited = exits.length ? (exits.find((at) => at >= row.created_at) ?? -1) : fallback
      const step = exits.length ? last(`kind <> 'session_end'`, Math.max(exited, 0)) : lastStep
      const line = redactSecrets(stripControl(row.body).replace(/\s+/g, " ").trim())
      const text = line.length > STEER_CLIP ? `${line.slice(0, /[\ud800-\udbff]/.test(line[STEER_CLIP - 1]!) ? STEER_CLIP - 1 : STEER_CLIP)}...` : line
      const seconds = Math.round((exited - row.created_at) / 1000)
      const before = `arrived ${seconds < 1 ? "under 1" : seconds} s before it exited`
      const when =
        row.created_at > exited
          ? "arrived after it exited"
          : step === null
            ? before
            : row.created_at > step
              ? `${before}, after its last step`
              : `${before}, unread`
      return `steer not applied: "${text}" (${shortId(row.id)}, ${when})`
    })
  }

  /** runtime groups: create, add, remove, rules, ls, show, drop, and pin or unpin for the human at a terminal */
  group(
    actor: ScopeActor,
    params: {
      action: "create" | "add" | "remove" | "rules" | "ls" | "show" | "drop" | "pin" | "unpin"
      name?: string
      endpoint?: string
      in?: string[]
      out?: string[]
      rules?: string[]
    },
  ): unknown {
    const me = this.actorRow(actor)
    const p = params ?? ({} as typeof params)
    this.needTerminal(actor, me, p.name === undefined ? undefined : `group:${String(p.name)}`)
    const now = this.now()
    if (p.action === "ls") {
      return this.allGroups()
        .filter((group) => this.seesGroup(me, group))
        .flatMap((group) => {
          const listed = {
            name: group.name,
            owner: this.ownerName(group.owner),
            members: this.membersFor(me, group).length,
            pinned: group.pinned,
            policy: group.policy,
          }
          const shadowed = me.kind === "human" && group.policy ? one<GroupRow>(this.sql, `SELECT * FROM groups WHERE name = ?`, group.name) : undefined
          if (!shadowed) return [listed]
          const ignored = {
            name: shadowed.name,
            owner: this.ownerName(shadowed.owner),
            members: this.runtimeMembers(shadowed.name).length,
            pinned: shadowed.pinned === 1,
            policy: false,
            ignored: "a policy group has this name",
          }
          return [listed, ignored]
        })
    }
    if (p.action === "create") {
      const name = groupName(p.name)
      const taken = this.groupByName(name)
      if (taken) {
        const owner = taken.policy ? "the policy file" : (this.namer(me).place(taken.owner) ?? "another endpoint")
        throw new RelayError("invalid_params", `group ${name} is owned by ${owner}; pick another name`)
      }
      const rules = this.groupRules(me, p, {})
      return this.scopeTx(() => {
        this.sql.all(
          `INSERT INTO groups (name, owner, tree, rules, pinned, created_at, id) VALUES (?, ?, ?, ?, 0, ?, ?)`,
          name,
          me.id,
          me.kind === "agent" ? (me.tree ?? me.id) : null,
          JSON.stringify(rules),
          now,
          newId("grp", now),
        )
        this.audit("scope_group", me.id, null, { ...this.actorDetail(actor, me), target: `group:${name}`, action: "create", after: rules })
        return this.groupView(this.groupByName(name)!, me)
      })
    }
    const group = this.groupByName(groupName(p.name))
    const underOwner = p.action === "add" && group !== undefined && this.descendantOf(me.id, group.owner)
    if (!group || !(this.seesGroup(me, group) || underOwner)) throw new RelayError("not_found", `no group ${String(p.name)}`)
    const detail = { ...this.actorDetail(actor, me), target: `group:${group.name}`, action: p.action }
    const refused = (reason: string, message: string) => this.scopeRefused(actor, me, { target: `group:${group.name}`, reason }, message)
    const steward = this.stewards(me, group)
    const ruled = !!(group.rules.in || group.rules.out)
    const loosensAll = () =>
      this.runtimeMembers(group.name).every(
        (row) => (row.id === me.id || this.authority(me, row)) && this.mayLoosen(me, row, { by: `group:${group.name}`, owner: group.owner }),
      )
    switch (p.action) {
      case "show":
        return this.groupView(group, me)
      case "add": {
        if (group.policy) throw refused("policy group", "the policy file sets this group's members")
        const target = p.endpoint === undefined ? me : this.scopeTarget(me, p.endpoint)
        if (target.kind !== "agent") throw new RelayError("invalid_params", "only agent endpoints join groups")
        if (target.id !== me.id && this.narrowOnly(actor)) throw refused("narrow only", "adding another endpoint to a group needs an authenticated session")
        const ok =
          target.id === me.id
            ? target.id === group.owner || this.descendantOf(target.id, group.owner)
            : me.kind === "human" || (me.id === group.owner && this.descendantOf(target.id, me.id)) || this.administers(me.id, this.scopeSubject(target))
        if (!ok) throw refused("no authority", `no authority to add ${this.address(target)} to ${group.name}`)
        this.scopeTx(() => {
          this.join(group.name, target.id, me.id, now)
          this.audit("scope_group", target.id, null, { ...detail, endpoint: this.address(target) })
          if (target.id !== me.id && this.authority(me, target)) {
            const sel = [`group:${group.name}`]
            this.allowInto(me, target, { in: sel, out: sel }, { ...detail, via: this.address(me), target: this.address(target), group: group.name }, group.name)
          }
        })
        return { name: group.name, endpoint: this.address(target), member: true }
      }
      case "remove": {
        if (group.policy) throw refused("policy group", "the policy file sets this group's members")
        const named = steward && p.endpoint !== undefined ? this.lookup(p.endpoint) : undefined
        const member = (row: EndpointRow | undefined) =>
          row !== undefined && one(this.sql, `SELECT 1 FROM group_members WHERE name = ? AND endpoint = ?`, group.name, row.id) !== undefined
        const target = member(named) ? named! : p.endpoint === undefined ? me : this.scopeTarget(me, p.endpoint)
        if (!member(target)) throw new RelayError("not_found", `${this.address(target)} is not in ${group.name}`)
        if (ruled) {
          if (this.narrowOnly(actor)) throw refused("narrow only", "removing a member lifts the group's caps: it needs an authenticated session")
          if (!this.authority(me, target) || !this.mayLoosen(me, target, { by: `group:${group.name}`, owner: group.owner })) {
            throw refused("no authority", `removing ${this.address(target)} from ${group.name} lifts its caps, which needs widening authority`)
          }
        } else if (target.id !== me.id && me.kind !== "human" && me.id !== group.owner && !this.authority(me, target))
          throw refused("no authority", `no authority over ${this.address(target)}`)
        this.scopeTx(() => {
          this.leave(group.name, target.id)
          this.audit("scope_group", target.id, null, { ...detail, endpoint: this.address(target) })
        })
        return { name: group.name, endpoint: this.address(target), member: false }
      }
      case "rules": {
        if (group.policy) throw refused("policy group", "the policy file sets this group's rules")
        if (!steward) throw refused("no authority", `only the owner, its ancestors, an admin or the human change ${group.name}'s rules`)
        const via = me.kind === "human" ? "human" : me.id
        const rules = this.groupRules(me, p, group.rules, via)
        const widened = (["in", "out"] as const).some((dir) => {
          const before = group.rules[dir]
          return !!before && (!rules[dir] || rules[dir].some((entry) => !before.some((e) => e.sel === entry.sel && e.group === entry.group)))
        })
        if (widened && this.narrowOnly(actor)) throw refused("narrow only", "loosening a group needs an authenticated session")
        if (widened && !loosensAll())
          throw refused("no authority", `loosening ${group.name} lifts caps on its members, which needs widening authority over each`)
        this.scopeTx(() => {
          this.sql.all(`UPDATE groups SET rules = ? WHERE name = ?`, JSON.stringify(rules), group.name)
          this.audit("scope_group", me.id, null, { ...detail, ...(widened ? { via: this.address(me) } : {}), before: group.rules, after: rules })
        })
        return this.groupView(this.groupByName(group.name)!, me)
      }
      case "drop": {
        if (group.policy) throw refused("policy group", "the policy file defines this group")
        if (!steward) throw refused("no authority", `only the owner, its ancestors, an admin or the human drop ${group.name}`)
        if (ruled && this.narrowOnly(actor)) throw refused("narrow only", "dropping a group lifts its caps: it needs an authenticated session")
        if (ruled && !loosensAll()) throw refused("no authority", `dropping ${group.name} lifts caps on its members, which needs widening authority over each`)
        this.scopeTx(() => {
          this.dropGroup(group.name)
          this.audit("scope_group", me.id, null, detail)
        })
        return { name: group.name, dropped: true }
      }
      case "pin":
      case "unpin": {
        if (actor.kind !== "human" || !actor.tty) throw refused("human only", "only the human at a terminal pins a group")
        if (group.policy) throw new RelayError("invalid_params", "a policy group is always pinned")
        this.sql.all(`UPDATE groups SET pinned = ? WHERE name = ?`, p.action === "pin" ? 1 : 0, group.name)
        this.audit("scope_group", me.id, null, detail)
        return this.groupView(this.groupByName(group.name)!, me)
      }
    }
    throw new RelayError("invalid_params", "action is create, add, remove, rules, ls, show, drop, pin or unpin")
  }

  /** admins of a tree or a group: granted and revoked by the human at a terminal; ls lists them (an agent sees its own), a row of a dropped group as stale */
  admin(actor: ScopeActor, params: { action: "grant" | "revoke" | "ls"; subject?: string; tree?: string; group?: string }): unknown {
    const me = this.actorRow(actor)
    const p = params ?? ({} as typeof params)
    this.needTerminal(actor, me, p.subject)
    const listed = (rows: { subject: string; scope_kind: string; scope: string; scope_id: string | null; granted_at: number }[]) =>
      rows.map((row) => ({
        subject: this.addressOf(row.subject),
        ...(row.scope_kind === "tree" ? { tree: this.addressOf(row.scope) } : { group: row.scope }),
        granted_at: iso(row.granted_at),
        ...(row.scope_kind === "group" && !this.grantedOn(row) ? { stale: true } : {}),
      }))
    if (p.action === "ls") {
      return listed(
        this.sql.all(
          `SELECT * FROM admins WHERE revoked_at IS NULL ${me.kind === "agent" ? "AND subject = ?" : ""} ORDER BY granted_at`,
          ...(me.kind === "agent" ? [me.id] : []),
        ),
      )
    }
    if (p.action !== "grant" && p.action !== "revoke") throw new RelayError("invalid_params", "action is grant, revoke or ls")
    if (actor.kind !== "human" || !actor.tty)
      throw this.scopeRefused(actor, me, { target: String(p.subject), reason: "human only" }, "only the human at a terminal grants or revokes admins")
    const subject = this.resolve(p.subject)
    if (subject.kind !== "agent") throw new RelayError("invalid_params", "an admin is an agent endpoint")
    if ((p.tree === undefined) === (p.group === undefined)) throw new RelayError("invalid_params", "name a tree or a group")
    let kind: "tree" | "group"
    let scope: string
    let scopeId: string | null = null
    if (p.tree !== undefined) {
      const root = this.resolve(p.tree)
      if (root.kind !== "agent") throw new RelayError("invalid_params", "a tree is named by one of its endpoints")
      kind = "tree"
      scope = root.tree ?? root.id
    } else {
      const group = this.groupByName(groupName(p.group))
      if (!group && p.action === "grant") throw new RelayError("not_found", `no group ${String(p.group)}`)
      kind = "group"
      scope = groupName(p.group)
      scopeId = group ? this.groupId(group) : null
    }
    const now = this.now()
    return this.scopeTx(() => {
      const held = `subject = ? AND scope_kind = ? AND scope = ? AND revoked_at IS NULL`
      if (p.action === "grant") {
        const active = one(this.sql, `SELECT 1 FROM admins WHERE ${held} AND scope_id IS ?`, subject.id, kind, scope, scopeId)
        if (!active) {
          this.sql.all(`UPDATE admins SET revoked_at = ? WHERE ${held}`, now, subject.id, kind, scope)
          this.sql.all(`INSERT INTO admins (subject, scope_kind, scope, scope_id, granted_at) VALUES (?, ?, ?, ?, ?)`, subject.id, kind, scope, scopeId, now)
          this.objIdentityChanged([subject.id])
        }
      } else {
        const revoked = this.sql.all<{ scope_id: string | null }>(
          `UPDATE admins SET revoked_at = ? WHERE ${held} RETURNING scope_id`,
          now,
          subject.id,
          kind,
          scope,
        )
        if (!revoked.length) throw new RelayError("not_found", `${this.address(subject)} is no admin of that ${kind}`)
        if (kind === "tree" || (scopeId && revoked.some((r) => r.scope_id === scopeId))) this.objIdentityChanged([subject.id])
      }
      this.audit("scope_admin", subject.id, null, {
        ...this.actorDetail(actor, me),
        target: this.address(subject),
        action: p.action,
        ...(kind === "tree" ? { tree: this.addressOf(scope) } : { group: scope }),
      })
      return listed(this.sql.all(`SELECT * FROM admins WHERE subject = ? AND revoked_at IS NULL ORDER BY granted_at`, subject.id))
    })
  }

  /**
   * whether `from` may message `to` and why; an agent asks about a pair holding itself or an endpoint it has authority over, each side one of
   * those or one it can see, else not_found
   */
  why(actor: ScopeActor, from: string, to: string): WhyResult {
    const me = this.actorRow(actor)
    const a = this.resolve(from)
    const b = this.resolve(to)
    if (me.kind === "agent") {
      const mine = (row: EndpointRow) => row.id === me.id || this.authority(me, row)
      const hidden = [a, b].findIndex((row) => !mine(row) && !this.sees(me, row))
      if (hidden >= 0 || !(mine(a) || mine(b))) throw unreachable(hidden === 1 ? to : from)
    } else if (!this.atTerminal(actor)) {
      const hidden = [a, b].findIndex((row) => row.id !== me.id && !this.mayMessage(me, row, true))
      if (hidden >= 0) throw unreachable(hidden === 0 ? from : to)
    }
    const decision = this.decide(this.scopeWorld(me.kind === "agent" ? me : undefined), a, b)
    const policy = policyRefusal(this.policy, this.subject(a), this.subject(b), this.policyBound)
    const limits = this.pairLimits(a, b)
    return {
      allowed: decision.allowed && policy === null && !limits.held,
      reasons: [...decision.reasons, ...(policy ? [policy] : []), ...limits.lines],
      ...(limits.pair ? { pair: limits.pair } : {}),
    }
  }

  /** why the scope refuses a message from `from` to `to`, or null; a reply to a message `to` sent `from` passes; `strict` drops an ancestor's pass */
  protected scopeRefusal(from: EndpointRow, to: EndpointRow, options: { replyTo?: MessageRow; unverified?: boolean; strict?: boolean } = {}): string | null {
    const decision = this.decide(this.scopeWorld(), from, to, options.replyTo, options.unverified, options.strict)
    return decision.allowed ? null : decision.reasons.at(-1)!
  }

  /**
   * throws when the scope refuses a message from `from` to `to`, and audits why: scope_refused with the refusing rule to an agent with authority
   * over `to`, else not_found, as for an unknown `address`
   */
  protected checkScope(from: EndpointRow, to: EndpointRow, address: string, replyTo?: MessageRow, unverified?: boolean): void {
    const decision = this.decide(this.scopeWorld(from, false), from, to, replyTo, unverified === true)
    if (decision.allowed) return
    const refusal = decision.reasons.at(-1)!
    this.auditOnce("scope_refused", from.id, { from: this.address(from), to: this.address(to), dir: decision.dir, reason: refusal })
    if (from.kind === "agent" && this.authority(from, to)) throw new RelayError("scope_refused", refusal)
    throw unreachable(address)
  }

  /** where a local endpoint sits: computed from its columns, its groups and the policy's groups */
  protected scopeSubject(row: EndpointRow): ScopeSubject {
    const memo = this.passMemo
    const hit = memo?.scopes.get(row.id)
    if (hit) return hit
    const scope = this.scopeSubjectNow(row)
    if (memo && this.passMemo === memo) memo.scopes.set(row.id, scope)
    return scope
  }

  /** the runtime groups `endpoint` is in, by name; a read pass reads every membership once */
  private memberships(endpoint: string): string[] {
    const memo = this.passMemo
    if (!memo) return this.sql.all<{ name: string }>(`SELECT name FROM group_members WHERE endpoint = ? ORDER BY name`, endpoint).map((r) => r.name)
    if (!memo.members) {
      const members = new Map<string, string[]>()
      for (const { endpoint, name } of this.sql.all<{ endpoint: string; name: string }>(`SELECT endpoint, name FROM group_members ORDER BY name`)) {
        const names = members.get(endpoint)
        if (names) names.push(name)
        else members.set(endpoint, [name])
      }
      if (this.passMemo === memo) memo.members = members
      return members.get(endpoint) ?? []
    }
    return memo.members.get(endpoint) ?? []
  }

  private scopeSubjectNow(row: EndpointRow): ScopeSubject {
    const tree = row.tree ?? row.id
    const root = tree === row.id ? row : this.byId(tree)
    const fixed = new Set((this.policy?.groups ?? []).map((group) => group.name))
    const runtime = this.memberships(row.id).filter((name) => !fixed.has(name))
    const scope: ScopeSubject = {
      id: row.id,
      tree,
      ancestors: this.ancestorsOf(row),
      groups: runtime,
      rootHandle: root?.handle ?? "",
      machine: this.scopeMachine(row),
      local: true,
    }
    const base = { ...this.plainSubject(row), scope }
    const fromPolicy = (this.policy?.groups ?? [])
      .filter((group) => !runtime.includes(group.name) && group.members.some((sel) => matches(sel, base, undefined, this.policyBound)))
      .map((group) => group.name)
    return { ...scope, groups: [...runtime, ...fromPolicy] }
  }

  protected scopeMachine(_row: EndpointRow): string | null {
    return this.hostMachine
  }

  private decide(world: ScopeWorld, a: EndpointRow, b: EndpointRow, replyTo?: MessageRow, unverified = false, strict = false): ScopeDecision {
    const solicited =
      replyTo !== undefined && replyTo.from_ep === b.id && a.id !== b.id && replyTo.created_at > (b.reset_at ?? -Infinity) && this.got(replyTo, a)
    return scopeDecision(world, world.node(a.id) ?? this.nodeOf(a), world.node(b.id) ?? this.nodeOf(b), {
      humanAlways: this.defaults().humanAlways,
      solicited,
      linked: a.id !== b.id && this.linkedAcross(a, b),
      unverified,
      strict,
    })
  }

  /** whether `row` got `message` since its last takeover: a delivery here, or for another machine's row, an address the message was sent to */
  protected got(message: MessageRow, row: EndpointRow): boolean {
    if (row.reset_at !== null && message.created_at <= row.reset_at) return false
    if (this.askedHuman(message, row)) return true
    if (one(this.sql, `SELECT 1 FROM deliveries WHERE message_id = ? AND endpoint = ?`, message.id, row.id)) return true
    return !this.localRow(row) && message.to_addr.split(",").some((address) => this.lookup(address)?.id === row.id)
  }

  /** reasons are written for `viewer`; with `hide`, a widener it does not see is named only as an ancestor or admin */
  protected scopeWorld(viewer?: EndpointRow, hide = true): ScopeWorld {
    const own = { nodes: new Map<string, ScopeNode | null>(), scope: { ancestors: new Map<string, string[]>(), limited: new Map<string, boolean>() } }
    let shown: Shown | undefined
    const visible = (viewer: EndpointRow) => {
      shown ??= this.visibility(viewer)
      return shown
    }
    return {
      ...(viewer ? { viewer: viewer.id } : {}),
      ...(viewer && hide ? { label: (id: string) => (visible(viewer).has(id) ? undefined : "an ancestor or admin") } : {}),
      node: (id) => {
        const memo = this.passMemo ?? own
        if (memo.nodes.has(id)) return memo.nodes.get(id) ?? undefined
        const row = this.byId(id)
        const outer = this.scopeMemo
        this.scopeMemo = memo.scope
        let node: ScopeNode | null
        try {
          node = row && !row.handle.startsWith(GONE_PREFIX) ? this.scopeNode(row) : null
        } finally {
          this.scopeMemo = outer
        }
        if ((this.passMemo ?? own) === memo) memo.nodes.set(id, node)
        return node ?? undefined
      },
      administers: (w, x) => x.subject.scope !== undefined && this.administers(w, x.subject.scope),
      group: (name) => {
        const group = GROUP_NAME.test(name) ? this.groupByName(name) : undefined
        return group ? { id: this.groupId(group), policy: group.policy, pinned: group.pinned } : undefined
      },
    }
  }

  /** an endpoint as the scope check sees it; a subclass supplies another machine's rows (their place, rules and caps) here */
  protected scopeNode(row: EndpointRow): ScopeNode {
    const subject = this.subjectOf(row)
    const base = { id: row.id, address: this.address(row), subject, human: row.kind === "human" && row.handle === HUMAN_HANDLE }
    if (row.kind !== "agent" || !subject.scope) return { ...base, rules: {}, caps: { caps: [], allow: {} }, groups: [], policy: [] }
    const groups: ScopeGroupRules[] = []
    for (const name of subject.scope.groups) {
      const group = this.groupByName(name)
      if (group) groups.push({ name, owner: group.owner, ...group.rules })
    }
    const caps = this.capsOf(row)
    return {
      ...base,
      rules: json<ScopeRules>(row.rules, {}),
      caps: { ...caps, caps: [...caps.caps, ...this.inheritedCaps(row, caps)] },
      groups,
      policy: this.policyCaps(subject),
    }
  }

  private policyCaps(subject: PolicySubject): ScopePolicyCap[] {
    return (this.policy?.rules ?? []).flatMap((rule) =>
      rule.scope && matches(rule.match, subject, undefined, this.policyBound)
        ? this.presetDirs().map((dir) => ({ dir, match: rule.match, sels: rule.scope!.map((sel) => this.policyEntry(sel)) }))
        : [],
    )
  }

  /** whether a policy `group:<name>` may match the group of that name now: a policy group always, any other only the one it bound to at load */
  private readonly policyBound = (name: string): boolean => {
    const bound = this.policyBinds.get(name)
    if (bound === undefined) return true
    const group = this.groupByName(name)
    return group !== undefined && this.groupId(group) === bound
  }

  /** a policy selector as an entry: a `group:<name>` naming no policy group carries the identity it bound to at load */
  private policyEntry(sel: string): ScopeEntry {
    const bound = sel.startsWith("group:") ? this.policyBinds.get(sel.slice("group:".length)) : undefined
    return bound === undefined ? { sel } : { sel, group: bound }
  }

  /**
   * under child_default inherit, a limited parent's limits on its child, derived live: `*` clipped via the parent in both directions, so the
   * child reaches only what the parent reaches; a parent row gone from the table counts as limited. Only the human lifts them
   */
  private inheritedCaps(row: EndpointRow, caps: ScopeCaps, depth = 0): ScopeCap[] {
    const dirs = (["in", "out"] as const).filter((dir) => !caps.lifted?.includes(dir))
    if (!row.parent_ep || !dirs.length || this.defaults().childDefault !== "inherit") return []
    const parent = this.byId(row.parent_ep)
    if (parent && !this.limited(parent, depth + 1)) return []
    return dirs.map((dir) => ({
      id: `inherited:${dir}`,
      dir,
      by: "inherited",
      sels: [{ sel: "*", via: row.parent_ep!, base: true }, ...(caps.allow[`inherited:${dir}`] ?? [])],
    }))
  }

  /** whether a stored, group or policy cap limits `row`, or an inherited one does */
  private limited(row: EndpointRow, depth: number): boolean {
    const known = (this.scopeMemo ?? this.passMemo?.scope)?.limited.get(row.id)
    if (known !== undefined) return known
    const limited = this.limitedNow(row, depth)
    ;(this.scopeMemo ?? this.passMemo?.scope)?.limited.set(row.id, limited)
    return limited
  }

  private limitedNow(row: EndpointRow, depth: number): boolean {
    if (depth > LIMITS.depthMax + 1) return true
    const caps = this.capsOf(row)
    if (caps.caps.length) return true
    const subject = this.subjectOf(row)
    if (
      subject.scope?.groups.some((name) => {
        const group = this.groupByName(name)
        return !!group && !!(group.rules.in || group.rules.out)
      })
    )
      return true
    if (this.policyCaps(subject).length) return true
    return this.inheritedCaps(row, caps, depth).length > 0
  }

  /** for an agent viewer, a root, parent or widener it does not see is null or named only as an ancestor or admin */
  private scopeViewOf(row: EndpointRow, viewer: EndpointRow): ScopeView {
    const node = this.scopeNode(row)
    const { name, place } = this.namer(viewer)
    const entries = (list: ScopeEntry[]) => list.map((entry) => (entry.via ? { sel: entry.sel, via: name(entry.via) } : { sel: entry.sel }))
    const caps: ScopeCap[] = node.caps.caps.map((cap) => ({
      id: cap.id,
      dir: cap.dir,
      by: cap.by === "inherited" ? `inherited from ${name(cap.sels[0]!.via!)}` : name(cap.by),
      sels: entries(cap.sels),
    }))
    for (const group of node.groups) {
      for (const dir of ["in", "out"] as const) {
        const rules = group[dir]
        if (rules)
          caps.push({
            id: groupCapKey(group.name, dir),
            dir,
            by: `group:${group.name}`,
            sels: entries([...rules, ...(node.caps.allow[groupCapKey(group.name, dir)] ?? [])]),
          })
      }
    }
    for (const cap of node.policy) caps.push({ id: `policy:${cap.match}:${cap.dir}`, dir: cap.dir, by: "policy", sels: entries(cap.sels) })
    return {
      address: this.address(row),
      tree: place(row.tree ?? row.id),
      parent: row.parent_ep ? place(row.parent_ep) : null,
      depth: row.depth ?? 0,
      rules: { ...(node.rules.in ? { in: node.rules.in } : {}), ...(node.rules.out ? { out: node.rules.out } : {}) },
      caps,
      groups: node.subject.scope?.groups ?? [],
      preset: presetOf(node, this.defaults().symmetric),
    }
  }

  private defaults(): { humanAlways: boolean; symmetric: boolean; childDefault: ScopePreset | "inherit"; verifyLineage: "spike" | boolean } {
    const d = this.policy?.defaults ?? {}
    return {
      humanAlways: d.human_always ?? true,
      symmetric: d.symmetric_presets ?? true,
      childDefault: d.child_default ?? "inherit",
      verifyLineage: d.verify_lineage ?? "spike",
    }
  }

  private presetDirs(): ScopeDirection[] {
    return this.defaults().symmetric ? ["in", "out"] : ["out"]
  }

  private actorRow(actor: ScopeActor): EndpointRow {
    if (actor?.kind === "human") return this.byHandle(HUMAN_HANDLE)!
    if (actor?.kind === "endpoint" && (actor.auth === "session" || actor.auth === "self" || actor.auth === "lineage")) {
      const row = this.mustEndpoint(actor.id)
      if (row.kind !== "agent") throw new RelayError("unauthorized", "this connection has no agent endpoint")
      return row
    }
    throw new RelayError("invalid_params", "an actor is the human or an endpoint")
  }

  private atTerminal(actor: ScopeActor): boolean {
    return actor.kind === "human" && actor.tty
  }

  /** the human's powers need a terminal: without one, a claim to be the human is any local process's */
  private needTerminal(actor: ScopeActor, me: EndpointRow, target: unknown, topic = false): void {
    if (actor.kind !== "human" || actor.tty) return
    throw this.scopeRefused(
      actor,
      me,
      { target: target === undefined ? null : String(target), ...(topic ? { topic: String(target) } : {}), reason: "no terminal" },
      "only the human at a terminal sets caps, grants, groups and admins",
    )
  }

  /** a plain shell's lineage and the human without a terminal may only narrow; the agent's own harness shell (`self`) acts as its session */
  private narrowOnly(actor: ScopeActor): boolean {
    return actor.kind === "human" ? !actor.tty : actor.auth === "lineage"
  }

  private actorDetail(actor: ScopeActor, me: EndpointRow): { by: string; auth: string } {
    return { by: this.address(me), auth: actor.kind === "human" ? (actor.tty ? "tty" : "no-tty") : actor.auth }
  }

  /** a refusal with its audit row; inside {@link scopeTx} the row is written after the rollback */
  private scopeRefused(actor: ScopeActor, me: EndpointRow, detail: Record<string, unknown>, message: string): RelayError {
    const error = new RelayError("scope_refused", message)
    const row = { endpoint: me.id, detail: { ...this.actorDetail(actor, me), ...detail } }
    if (this.scopeDepth > 0) this.deferred.set(error, row)
    else this.audit("scope_refused", row.endpoint, null, row.detail)
    return error
  }

  private scopeTx<T>(fn: () => T): T {
    this.scopeDepth++
    try {
      return this.tx(fn)
    } catch (error) {
      const row = error instanceof RelayError ? this.deferred.get(error) : undefined
      // The rollback restores session ordering and any endpoint the claim tried to rehome.
      if (row && "placement" in row) throw row.placement()
      if (row?.once && this.scopeDepth === 1) this.auditOnce("scope_refused", row.endpoint, row.detail)
      else if (row && this.scopeDepth === 1) this.audit("scope_refused", row.endpoint, null, row.detail)
      throw error
    } finally {
      this.scopeDepth--
    }
  }

  /** an agent endpoint the actor finds by address: itself, one it has authority over, or one it may message; else not_found, as for an unknown one */
  private scopeTarget(me: EndpointRow, address: unknown): EndpointRow {
    const row = this.resolve(address)
    if (row.kind !== "agent" || !this.localRow(row) || (me.kind === "agent" && !this.discovers(me, row))) {
      throw unreachable(address)
    }
    return row
  }

  /**
   * whether `a` may message `b`, or `b` may message `a` while `b` has a list, sits in `a`'s tree or is a root: neither an ancestor's pass
   * down nor another tree's worker reaching a root by the default reach makes the sender visible to the recipient
   */
  private sees(a: EndpointRow, b: EndpointRow): boolean {
    if (this.mayMessage(a, b)) return true
    const node = this.nodeOf(b)
    return (hasScope(node) || isRoot(node) || !crossFleet(this.nodeOf(a), node)) && this.mayMessage(b, a, false, true)
  }

  private mayMessage(from: EndpointRow, to: EndpointRow, unverified = false, strict = false): boolean {
    return (
      this.scopeRefusal(from, to, { unverified, strict }) === null &&
      policyRefusal(this.policy, this.subjectOf(from), this.subjectOf(to), this.policyBound) === null
    )
  }

  /** the human; an ancestor; an admin of the endpoint's tree or of a group it is in. Never the endpoint itself */
  private authority(w: EndpointRow, d: EndpointRow): boolean {
    if (w.kind === "human") return true
    if (w.kind !== "agent" || w.id === d.id) return false
    return this.ancestorsOf(d).includes(w.id) || this.administers(w.id, this.scopeSubject(d))
  }

  /**
   * whether `me` may loosen a cap on `d`: the human any but the policy's; an admin any but the policy's and the human's; otherwise caps set by
   * `me` or its descendants, and caps of groups owned by `me` or its descendants
   */
  private mayLoosen(me: EndpointRow, d: EndpointRow, cap: { by: string; owner?: string }): boolean {
    const setter = cap.owner ?? cap.by
    if (cap.by === "policy" || setter === "policy") return false
    if (me.kind === "human") return true
    if (setter === "inherited") return false
    if (setter === "human" || this.byId(setter)?.kind === "human") return false
    if (this.administers(me.id, this.scopeSubject(d))) return true
    return setter === me.id || this.descendantOf(setter, me.id)
  }

  /** whether `w` administers `x`'s tree or a group `x` is in; a group admin row holds only for the group it was granted on */
  private administers(w: string, x: ScopeSubject): boolean {
    return this.adminRows(w).some((row) => (row.scope_kind === "tree" ? row.scope === x.tree : x.groups.includes(row.scope) && this.grantedOn(row)))
  }

  private adminOfGroup(w: string, group: Group): boolean {
    return this.adminRows(w).some((row) => (row.scope_kind === "tree" ? row.scope === (group.tree ?? "") : row.scope === group.name && this.grantedOn(row)))
  }

  private adminRows(w: string): AdminScope[] {
    return this.passMemo?.admins?.get(w) ?? this.sql.all(`SELECT scope_kind, scope, scope_id FROM admins WHERE subject = ? AND revoked_at IS NULL`, w)
  }

  /** whether a group admin row's group is the one of that name now; a row without an identity holds for none */
  private grantedOn(row: { scope: string; scope_id: string | null }): boolean {
    if (row.scope_id === null) return false
    const group = this.groupByName(row.scope)
    return group !== undefined && this.groupId(group) === row.scope_id
  }

  /** ancestor ids, nearest first */
  private ancestorsOf(row: EndpointRow): string[] {
    const memo = (this.scopeMemo ?? this.passMemo?.scope)?.ancestors
    const hit = memo?.get(row.id)
    if (hit) return hit
    const out: string[] = []
    let id = row.parent_ep
    while (id && id !== row.id && !out.includes(id) && out.length <= LIMITS.depthMax) {
      out.push(id)
      id = this.byId(id)?.parent_ep ?? null
    }
    memo?.set(row.id, out)
    if (memo && !id) for (const [i, above] of out.entries()) memo.set(above, out.slice(i + 1))
    return out
  }

  private descendantOf(id: string, ancestor: string): boolean {
    const row = this.byId(id)
    return row !== undefined && this.ancestorsOf(row).includes(ancestor)
  }

  private capsOf(row: EndpointRow): ScopeCaps {
    const caps = json<Partial<ScopeCaps>>(row.caps, {})
    return { caps: caps.caps ?? [], allow: caps.allow ?? {}, ...(caps.lifted?.length ? { lifted: caps.lifted } : {}) }
  }

  private saveCaps(id: string, caps: ScopeCaps): void {
    for (const [key, entries] of Object.entries(caps.allow)) if (!entries.length) delete caps.allow[key]
    this.sql.all(
      `UPDATE endpoints SET caps = ? WHERE id = ?`,
      caps.caps.length || Object.keys(caps.allow).length || caps.lifted?.length ? JSON.stringify(caps) : null,
      id,
    )
  }

  private agentRows(): EndpointRow[] {
    return this.sql.all<EndpointRow>(`SELECT * FROM endpoints WHERE kind = 'agent' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'`)
  }

  private listed(): EndpointRow[] {
    const memo = this.passMemo
    if (memo?.listed) return memo.listed
    const rows = this.sql
      .all<EndpointRow>(
        `SELECT * FROM endpoints WHERE kind != 'system' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' ORDER BY kind DESC, handle`,
      )
      .filter((row) => this.listable(row))
    if (memo && this.passMemo === memo) {
      memo.listed = rows
      for (const row of rows) memo.rows.set(row.id, row)
    }
    return rows
  }

  /** the listed rows `list` may show with `historic` and without `all`: a superset of its filter */
  private recent(cutoff: number): EndpointRow[] {
    return this.listedWhere(
      `(connections > 0 OR kind = 'human' OR COALESCE(last_seen, 0) >= ? OR wake IS NOT NULL OR hibernate IS NOT NULL OR substr(session, 1, 4) = 'sub:' OR ${this.recentAlso()})`,
      cutoff,
    )
  }

  /**
   * the listed rows that are not historic, a superset, or null when no agent ever is. Reads only those rows: every row of another kind
   * (endpoints_other), which is never historic, and the agents whose activity is their last_seen within ACTIVE_LEAD_MS (endpoints_seen), further ahead of it
   * ({@link activeBy}), or known in memory ({@link activeIds})
   */
  private active(now: number): EndpointRow[] | null {
    const since = now - this.historicAfterS * 1000
    if (!Number.isFinite(since)) return null
    const { index, expr } = this.activeBy()
    return this.listedWhere(
      `rowid IN (SELECT rowid FROM endpoints INDEXED BY endpoints_other WHERE kind != 'agent'
       UNION ALL SELECT rowid FROM endpoints INDEXED BY endpoints_seen WHERE COALESCE(last_seen, created_at) >= ?
       UNION ALL SELECT rowid FROM endpoints INDEXED BY ${index} WHERE ${this.activeAhead()} AND ${expr} >= ?
       UNION ALL SELECT rowid FROM endpoints WHERE id IN (SELECT value FROM json_each(?)))`,
      since - ACTIVE_LEAD_MS,
      since,
      JSON.stringify(this.activeIds(since)),
    )
  }

  private listedWhere(condition: string, ...params: SqlValue[]): EndpointRow[] {
    const rows = this.sql
      .all<EndpointRow>(
        `SELECT * FROM endpoints WHERE kind != 'system' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' AND ${condition}
         ORDER BY kind DESC, handle`,
        ...params,
      )
      .filter((row) => this.listable(row))
    this.known(rows)
    return rows
  }

  /**
   * {@link activeAt} in SQL, but for what only memory holds, and the index over it. A changed expression takes a new index name: a store
   * keeps the index it built under the old one
   */
  protected activeBy(): { index: string; expr: string } {
    return {
      index: "endpoints_active",
      expr: "MAX(created_at, COALESCE(last_seen, 0), COALESCE(hook_seen, 0), COALESCE(last_received_at, 0), COALESCE(mail_at, 0))",
    }
  }

  /** the ids of rows active at or after `since` by what only memory holds */
  protected activeIds(_since: number): string[] {
    return []
  }

  private activeAhead(): string {
    return `${this.activeBy().expr} > COALESCE(last_seen, created_at) + ${ACTIVE_LEAD_MS}`
  }

  /** an SQL condition that holds for every row whose {@link activeAt} is `since` or later: a superset, so a subclass's activity is never lost */
  protected activeSql(since: number): { sql: string; params: SqlValue[] } {
    return { sql: `${this.activeBy().expr} >= ?`, params: [since] }
  }

  /**
   * presence and activity counts over every endpoint but the human's and the relay's, read only: no sweep, no view. `active[i]` counts
   * the endpoints whose {@link activeAt} is at or after `since[i]`; only rows that may be live or active are read
   */
  endpointCounts(since: number[]): { online: number; idle: number; hibernated: number; active: number[] } {
    const now = this.now()
    const active = this.activeSql(Math.min(now, ...since))
    const counts = { online: 0, idle: 0, hibernated: 0, active: since.map(() => 0) }
    for (const row of this.sql.all<EndpointRow>(
      `SELECT * FROM endpoints WHERE handle NOT IN (?, ?) AND (connections > 0 OR hook_seen IS NOT NULL OR wake IS NOT NULL OR hibernate IS NOT NULL
       OR substr(session, 1, 4) = 'sub:' OR ${this.recentAlso()} OR ${active.sql})`,
      HUMAN_HANDLE,
      SYSTEM_HANDLE,
      ...active.params,
    )) {
      const presence = this.shownPresenceOf(row, now)
      if (presence !== "offline") counts[presence]++
      const at = this.activeAt(row)
      since.forEach((s, i) => {
        if (at >= s) counts.active[i]!++
      })
    }
    return counts
  }

  /** the presence a view of `row` shows */
  protected shownPresenceOf(row: EndpointRow, now: number): Presence {
    return this.presence(row, now)
  }

  /** an SQL condition over `endpoints` for the idle rows {@link sweep} keeps anyway: a subclass's rows that still hold something of their own */
  protected purgeKeeps(): string {
    return "0"
  }

  /** a further SQL condition for {@link recent}: a subclass's rows that list as hibernated by a column of its own */
  protected recentAlso(): string {
    return "0"
  }

  /** whether a row is one of this relay's endpoints at all, rather than a stand-in for a sender it only received from */
  protected listable(_row: EndpointRow): boolean {
    return true
  }

  private ruleParams(params: { scope?: unknown; allow?: unknown; in?: unknown; out?: unknown }): {
    scope?: ScopePreset
    allow?: string[]
    in?: string[]
    out?: string[]
  } {
    const out: { scope?: ScopePreset; allow?: string[]; in?: string[]; out?: string[] } = {}
    if (params.scope !== undefined) {
      if (!SCOPE_PRESETS.includes(params.scope as ScopePreset)) throw new RelayError("invalid_params", `scope is one of ${SCOPE_PRESETS.join(", ")}`)
      out.scope = params.scope as ScopePreset
    }
    for (const key of ["allow", "in", "out"] as const) if (params[key] !== undefined) out[key] = selectorList(params[key], key)
    return out
  }

  /** a group's rules from `rules` (both directions under symmetric presets, else out), `in` and `out`; entries new to a direction carry `via` */
  private groupRules(me: EndpointRow, params: { in?: unknown; out?: unknown; rules?: unknown }, prev: Group["rules"], via?: string): Group["rules"] {
    const next: Partial<Record<ScopeDirection, string[]>> = {}
    if (params.rules !== undefined) for (const dir of this.presetDirs()) next[dir] = selectorList(params.rules, "rules", true)
    if (params.in !== undefined) next.in = selectorList(params.in, "in", true)
    if (params.out !== undefined) next.out = selectorList(params.out, "out", true)
    for (const sels of Object.values(next)) this.needGroups(me, sels, true)
    const rules: Group["rules"] = { ...prev }
    for (const [dir, sels] of Object.entries(next) as [ScopeDirection, string[]][]) {
      const before = prev[dir]
      rules[dir] = [...new Set(sels)].map((sel) => this.rebound(before?.find((entry) => entry.sel === sel)) ?? this.entry(sel, before && via ? via : undefined))
    }
    return rules
  }

  /** the policy's group of that name, else the runtime one: a runtime group a policy group shadows is ignored */
  private groupByName(name: string): Group | undefined {
    const fixed = this.policy?.groups?.find((group) => group.name === name)
    if (fixed) {
      const rules: Group["rules"] = {}
      const entries = (sels: string[]) => sels.map((sel) => this.policyEntry(sel))
      if (fixed.rules) for (const dir of this.presetDirs()) rules[dir] = entries(fixed.rules)
      if (fixed.in) rules.in = entries(fixed.in)
      if (fixed.out) rules.out = entries(fixed.out)
      return { name, owner: "policy", tree: null, rules, pinned: true, policy: true, id: "policy" }
    }
    const row = one<GroupRow>(this.sql, `SELECT * FROM groups WHERE name = ?`, name)
    if (!row) return undefined
    return { name: row.name, owner: row.owner, tree: row.tree, rules: json(row.rules, {}), pinned: row.pinned === 1, policy: false, id: row.id }
  }

  /**
   * refuses a `group:<name>` (but `group:self` in a group's rules) naming no group `me` may name: the human any group, an agent a policy or
   * pinned group, the human's, one in its fleet or one it sees. A group elsewhere answers as no group, so the refusal is no oracle
   */
  protected needGroups(me: EndpointRow, sels: string[] | null | undefined, groupRules = false): void {
    for (const sel of sels ?? []) {
      if (!sel.startsWith("group:") || (groupRules && sel === "group:self")) continue
      const name = sel.slice("group:".length)
      const group = GROUP_NAME.test(name) && name !== "self" ? this.groupByName(name) : undefined
      const nameable =
        !!group &&
        (me.kind === "human" || group.policy || group.pinned || group.tree === null || group.tree === (me.tree ?? me.id) || this.seesGroup(me, group))
      if (!nameable) throw new RelayError("invalid_params", `no group ${name}`)
    }
  }

  /** a group's identity, unique to its row: a dropped and remade group of the same name is another group */
  private groupId(group: Group): string {
    return group.id
  }

  /** a selector as set now, `via` a widener: a `group:<name>` binds to the group of that name, when there is one */
  private entry(sel: string, via?: string): ScopeEntry {
    const name = sel.startsWith("group:") ? sel.slice("group:".length) : undefined
    const group = name !== undefined && GROUP_NAME.test(name) && name !== "self" ? this.groupByName(name) : undefined
    return { sel, ...(via !== undefined ? { via } : {}), ...(group ? { group: this.groupId(group) } : {}) }
  }

  /** a kept entry set again: a `group:<name>` binds to the group of that name now, when there is one */
  private rebound(entry: ScopeEntry | undefined): ScopeEntry | undefined {
    const group = entry && this.entry(entry.sel).group
    return group === undefined || group === entry!.group ? entry : { ...entry!, group }
  }

  /** whether setting `next` as own rules in `dir` rebinds a `group:` selector the rules keep to another group */
  private rebindsRule(rules: ScopeRules, dir: ScopeDirection, next: string[] | null | undefined): boolean {
    const before = rules.groups?.[dir] ?? {}
    return (next ?? []).some((sel) => rules[dir]?.includes(sel) && (this.entry(sel).group ?? before[sel]) !== before[sel])
  }

  /** a new row's own rules: each `group:` selector bound to the group of that name now */
  protected boundRules(own: ScopeRules): ScopeRules {
    const rules: ScopeRules = {}
    for (const dir of ["in", "out"] as const) if (own[dir]) this.setRule(rules, dir, own[dir])
    return rules
  }

  /** sets own rules in `dir` to `next` (null clears them): a group selector binds to the group of that name now, or keeps its binding when there is none */
  private setRule(rules: ScopeRules, dir: ScopeDirection, next: string[] | null | undefined): void {
    const before = rules.groups?.[dir] ?? {}
    const bound: Record<string, string> = {}
    for (const sel of next ?? []) {
      const id = this.entry(sel).group ?? (rules[dir]?.includes(sel) ? before[sel] : undefined)
      if (id) bound[sel] = id
    }
    if (next) rules[dir] = next
    else delete rules[dir]
    const groups = { ...rules.groups }
    if (Object.keys(bound).length) groups[dir] = bound
    else delete groups[dir]
    if (Object.keys(groups).length) rules.groups = groups
    else delete rules.groups
  }

  private allGroups(): Group[] {
    const names = [
      ...this.sql.all<{ name: string }>(`SELECT name FROM groups ORDER BY name`).map((row) => row.name),
      ...(this.policy?.groups ?? []).map((group) => group.name),
    ]
    return [...new Set(names)].map((name) => this.groupByName(name)!)
  }

  private groupMembers(group: Group): EndpointRow[] {
    if (!group.policy) return this.runtimeMembers(group.name)
    return this.agentRows().filter((row) => this.scopeSubject(row).groups.includes(group.name))
  }

  private runtimeMembers(name: string): EndpointRow[] {
    return this.sql.all<EndpointRow>(
      `SELECT e.* FROM group_members m JOIN endpoints e ON e.id = m.endpoint WHERE m.name = ? AND substr(e.handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' ORDER BY e.handle`,
      name,
    )
  }

  /** the human, the owner, a member, an admin of the group or its tree, or an endpoint with authority over the owner */
  private seesGroup(me: EndpointRow, group: Group): boolean {
    if (me.kind === "human" || group.owner === me.id || this.adminOfGroup(me.id, group)) return true
    const owner = group.policy ? undefined : this.byId(group.owner)
    if (owner && this.authority(me, owner)) return true
    return this.scopeSubject(me).groups.includes(group.name)
  }

  /** whether `me` may find `row` by address: the human finds all; an agent itself, what it has authority over and what it may message */
  private discovers(me: EndpointRow, row: EndpointRow): boolean {
    return me.kind === "human" || row.id === me.id || this.authority(me, row) || this.mayMessage(me, row)
  }

  private groupView(group: Group, viewer: EndpointRow) {
    const { name, place } = this.namer(viewer)
    const rules: { in?: ScopeEntry[]; out?: ScopeEntry[] } = {}
    for (const dir of ["in", "out"] as const) {
      const list = group.rules[dir]
      if (list) rules[dir] = list.map((entry) => (entry.via ? { sel: entry.sel, via: name(entry.via) } : { sel: entry.sel }))
    }
    return {
      name: group.name,
      owner: this.ownerName(group.owner),
      tree: group.tree ? place(group.tree) : null,
      pinned: group.pinned,
      policy: group.policy,
      rules,
      members: this.membersFor(viewer, group).map((row) => this.address(row)),
    }
  }

  /** a steward sees every member, since it may remove any; others what they find */
  private membersFor(me: EndpointRow, group: Group): EndpointRow[] {
    const all = this.groupMembers(group)
    return this.stewards(me, group) ? all : all.filter((row) => this.discovers(me, row))
  }

  /** the owner, its ancestors, an admin of the group or its tree, or the human */
  private stewards(me: EndpointRow, group: Group): boolean {
    return me.kind === "human" || me.id === group.owner || this.descendantOf(group.owner, me.id) || this.adminOfGroup(me.id, group)
  }

  /** endpoint ids as `viewer` may read them: `place` is null and `name` an ancestor or admin for an agent viewer that does not see the id */
  private namer(viewer: EndpointRow): { name: (id: string) => string; place: (id: string) => string | null } {
    let shown: Shown | undefined
    const hides = (id: string) => {
      if (viewer.kind !== "agent") return false
      shown ??= this.visibility(viewer)
      return !shown.has(id)
    }
    return {
      name: (id) => (id === "human" || id === "policy" ? id : hides(id) ? "an ancestor or admin" : this.addressOf(id)),
      place: (id) => (hides(id) ? null : this.addressOf(id)),
    }
  }

  private ownerName(owner: string): string {
    return owner === "policy" ? owner : this.addressOf(owner)
  }

  private join(name: string, endpoint: string, addedBy: string, now: number): void {
    const reconcile = this.groupAuthorityChange(endpoint)
    this.sql.all(`INSERT OR IGNORE INTO group_members (name, endpoint, added_by, at) VALUES (?, ?, ?, ?)`, name, endpoint, addedBy, now)
    reconcile?.()
  }

  /** a member leaves, and its allowances into the group's caps, and those its membership gave, go with it */
  private leave(name: string, endpoint: string): void {
    const reconcile = this.groupAuthorityChange(endpoint)
    this.sql.all(`DELETE FROM group_members WHERE name = ? AND endpoint = ?`, name, endpoint)
    reconcile?.()
    this.pruneTopics()
    const row = this.byId(endpoint)
    if (!row?.caps) return
    const caps = this.capsOf(row)
    delete caps.allow[groupCapKey(name, "in")]
    delete caps.allow[groupCapKey(name, "out")]
    const kept = (entries: ScopeEntry[]) => entries.filter((entry) => !(entry.member && entry.sel === `group:${name}`))
    for (const cap of caps.caps) cap.sels = kept(cap.sels)
    for (const key of Object.keys(caps.allow)) caps.allow[key] = kept(caps.allow[key]!)
    this.saveCaps(row.id, caps)
  }

  private dropGroup(name: string): void {
    for (const { endpoint } of this.sql.all<{ endpoint: string }>(`SELECT endpoint FROM group_members WHERE name = ?`, name)) this.leave(name, endpoint)
    this.sql.all(`DELETE FROM groups WHERE name = ?`, name)
  }

  /** the members of `group:<name>` (the sender must be one) or the sender's `tree:children`, those in its scope, the sender excluded; a reply reaches the asker */
  private expand(sender: EndpointRow, text: string, replyTo?: MessageRow): EndpointRow[] {
    let members: EndpointRow[]
    if (text === "tree:children") {
      members = this.sql.all<EndpointRow>(
        `SELECT * FROM endpoints WHERE parent_ep = ? AND kind = 'agent' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' ORDER BY handle`,
        sender.id,
      )
    } else {
      const name = text.slice("group:".length)
      const group = GROUP_NAME.test(name) ? this.groupByName(name) : undefined
      if (!group || sender.kind !== "agent" || !this.scopeSubject(sender).groups.includes(name)) throw unreachable(text)
      members = this.groupMembers(group)
    }
    const reached = members.filter((row) => row.id !== sender.id && this.localRow(row) && this.scopeRefusal(sender, row, replyTo ? { replyTo } : {}) === null)
    if (!reached.length) throw unreachable(text)
    if (reached.length > LIMITS.fanOutMax) throw new RelayError("too_large", `${text} reaches ${reached.length} endpoints, more than ${LIMITS.fanOutMax}`)
    return reached
  }

  /** the per-tree circuit breaker: a paused tree sends only to the human; past the caps it pauses, and the human and the root are told */
  private treeGuard(sender: EndpointRow, tree: string, sends: number, now: number, to: string[], about: { topic?: string } = {}): void {
    const pair = `tree:${tree}`
    const root = this.byId(tree)
    const name = root ? this.address(root) : tree
    const blocked = one<{ until: number }>(this.sql, `SELECT until FROM blocks WHERE pair = ? AND until > ?`, pair, now)
    if (blocked) {
      throw this.refuse(
        sender.id,
        "loop_guard",
        `the tree of ${name} is paused: it sent too many messages; only the human can be messaged`,
        Math.ceil((blocked.until - now) / 1000),
        {
          to,
          ...about,
          tree: name,
          until: iso(blocked.until),
        },
      )
    }
    const count = (windowS: number) =>
      one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM tree_events WHERE tree = ? AND at > ?`, tree, now - windowS * 1000)!.n
    const minute = Number.isFinite(this.rates.treePerMinute) ? count(60) : 0
    const hour = Number.isFinite(this.rates.treePerHour) ? count(3600) : 0
    if (minute + sends <= this.rates.treePerMinute && hour + sends <= this.rates.treePerHour) return
    const until = now + this.rates.treePauseS * 1000
    this.sql.all(`INSERT OR REPLACE INTO blocks (pair, until) VALUES (?, ?)`, pair, until)
    this.audit("loop_guard", sender.id, null, { tree: name, minute, hour, until: iso(until) })
    const text = `relay paused the tree of ${name} for ${this.rates.treePauseS / 60} minutes: ${minute} messages in the last minute, ${hour} in the last hour. Messages to the human still pass.`
    this.notice(text)
    if (root && root.kind === "agent" && !root.handle.startsWith(GONE_PREFIX)) this.notice(text, root)
    throw this.refuse(
      sender.id,
      "loop_guard",
      `the tree of ${name} sent too many messages and is paused for ${this.rates.treePauseS / 60} minutes`,
      this.rates.treePauseS,
      {
        to,
        ...about,
        tree: name,
        limit: minute + sends > this.rates.treePerMinute ? this.rates.treePerMinute : this.rates.treePerHour,
        window_s: minute + sends > this.rates.treePerMinute ? 60 : 3600,
      },
    )
  }

  // topics

  /** the name of the topic `address` names on this core: a local one here, the account's own on a hub */
  protected topicName(address: unknown): string {
    const ref = parseTopic(address, ["me", "local", this.user])
    if (ref.org !== null) throw unreachable(address)
    return ref.name
  }

  /** how a topic of this core is addressed */
  protected topicAddress(name: string): string {
    return localTopic(name)
  }

  /** whether `row` is an endpoint a topic of this core can admit: this host's own agents and human */
  protected topicLocal(row: EndpointRow): boolean {
    return (row.kind === "agent" || row.kind === "human") && this.localRow(row) && !row.handle.startsWith(GONE_PREFIX)
  }

  /** whether `topic` admits `row`: its owner, the owner's descendants, its members and, as opened, the owner's tree, a group or every agent */
  protected topicAdmits(topic: TopicRow, row: EndpointRow): boolean {
    if (!this.topicLocal(row)) return false
    if (row.kind === "human" || row.id === topic.owner) return true
    if (one(this.sql, `SELECT 1 FROM topic_members WHERE topic = ? AND endpoint = ?`, topic.id, row.id)) return true
    const owner = this.byId(topic.owner)
    if (owner && this.topicBelow(row, owner)) return true
    const access = topic.access as TopicAccess
    if (access === "private") return false
    if (access === "tree") return owner !== undefined && owner.kind === "agent" && this.topicSameTree(row, owner)
    if (access.startsWith("group:")) {
      const group = this.groupByName(access.slice("group:".length))
      return group !== undefined && this.groupId(group) === topic.grp && this.scopeSubject(row).groups.includes(group.name)
    }
    return true
  }

  /** an agent a topic can admit that `me` finds by address: one it discovers or sits above; else not_found, as for an unknown one */
  private topicTarget(me: EndpointRow, address: unknown): EndpointRow {
    const row = this.resolve(address)
    if (row.kind !== "agent" || !this.topicLocal(row)) throw unreachable(address)
    if (me.kind === "agent" && row.id !== me.id && !this.discovers(me, row) && !this.topicBelow(row, me)) throw unreachable(address)
    return row
  }

  /** whether the endpoint can take part in topics here */
  topicMember(endpoint: string): boolean {
    const row = this.byId(endpoint)
    return row !== undefined && this.topicLocal(row)
  }

  /** why scope refuses a topic delivery from `sender` to `row`, or null */
  protected topicScopeRefusal(sender: EndpointRow, row: EndpointRow, unverified: boolean): string | null {
    return this.scopeRefusal(sender, row, { unverified })
  }

  /** the actor's row; a human actor acts as its own human endpoint `self` when it names one (another machine's human, on a hub) */
  private topicActor(actor: ScopeActor, self?: string): EndpointRow {
    if (actor.kind === "human" && self !== undefined) {
      const row = this.mustEndpoint(self)
      if (row.kind === "human") return row
    }
    return this.actorRow(actor)
  }

  /**
   * the subscribers of other accounts a publish reaches, by account, as a hub keeps them; `refused` counts those `sender`'s scope keeps out.
   * A broker has none
   */
  protected topicContacts(_topic: TopicRow, _sender: EndpointRow): { contacts: NonNullable<Published["contacts"]>; refused: number } {
    return { contacts: [], refused: 0 }
  }

  /** subscriptions of other accounts' endpoints a hub keeps: counted toward a topic's cap and shown in its count */
  protected topicContactCount(_topic: TopicRow): number {
    return 0
  }

  /** drops what a hub keeps of other accounts' subscriptions to the topic: all of them, or with `narrowed` only if it is no longer open to all */
  protected dropTopicContacts(_topic: TopicRow, _narrowed: boolean): void {}

  /** whether `row` is a descendant of `ancestor` */
  protected topicBelow(row: EndpointRow, ancestor: EndpointRow): boolean {
    return this.descendantOf(row.id, ancestor.id)
  }

  /** whether `row` sits in `owner`'s tree as it stands now */
  protected topicSameTree(row: EndpointRow, owner: EndpointRow): boolean {
    return (row.tree ?? row.id) === (owner.tree ?? owner.id)
  }

  /** the owner, an ancestor or tree admin of the owner, or the human */
  protected topicSteward(me: EndpointRow, topic: TopicRow): boolean {
    if (me.kind === "human" || me.id === topic.owner) return true
    const owner = this.byId(topic.owner)
    if (owner === undefined || owner.kind !== "agent") return false
    const tree = owner.tree ?? owner.id
    return this.topicBelow(owner, me) || this.adminRows(me.id).some((row) => row.scope_kind === "tree" && row.scope === tree)
  }

  /** why the policy keeps `from` from publishing to a topic of the org's hub, or null: a `send_to` rule naming it, which only this broker can apply */
  sendToLimits(from: string): string | null {
    const sender = this.subject(this.mustEndpoint(from))
    const rule = this.policy?.rules.find((r) => r.send_to && matches(r.match, sender, undefined, this.policyBound))
    return rule ? `the relay policy (${rule.match}, send_to) limits whom this endpoint messages, which a global topic cannot check` : null
  }

  /** the audit rows but those about a topic `viewer` may not see: a writer records the topic a row is about in `detail.topic` */
  topicRowsFor<T extends { detail: Record<string, unknown> }>(viewer: string, rows: T[]): T[] {
    const known = new Map<string, boolean>()
    return rows.filter(({ detail: { topic } }) => {
      if (typeof topic !== "string") return true
      if (!known.has(topic)) known.set(topic, this.topicVisible(viewer, topic))
      return known.get(topic)!
    })
  }

  /** whether `viewer` may see the topic `address` names: admitted or a steward */
  topicVisible(viewer: string, address: string): boolean {
    const me = this.byId(viewer)
    if (!me) return false
    try {
      const topic = one<TopicRow>(this.sql, `SELECT * FROM topics WHERE name = ?`, this.topicName(address))
      return topic !== undefined && (this.topicAdmits(topic, me) || this.topicSteward(me, topic))
    } catch (error) {
      if (error instanceof RelayError) return false
      throw error
    }
  }

  private topicPublisher(topic: TopicRow, row: EndpointRow): boolean {
    if (!this.topicAdmits(topic, row)) return false
    if (topic.publish !== "restricted" || this.topicSteward(row, topic)) return true
    return one(this.sql, `SELECT 1 FROM topic_members WHERE topic = ? AND endpoint = ? AND publish = 1`, topic.id, row.id) !== undefined
  }

  /** the topic `address` names, when `me` may see it (admitted or a steward); else not_found, as for no topic */
  private seenTopic(me: EndpointRow, address: unknown): TopicRow {
    const name = this.topicName(address)
    const topic = one<TopicRow>(this.sql, `SELECT * FROM topics WHERE name = ?`, name)
    if (!topic || !(this.topicAdmits(topic, me) || this.topicSteward(me, topic))) throw new RelayError("not_found", `no topic ${String(address).trim()}`)
    return topic
  }

  private topicGroup(me: EndpointRow, access: TopicAccess): string | null {
    if (!access.startsWith("group:")) return null
    const name = access.slice("group:".length)
    this.needGroups(me, [access])
    return this.groupId(this.groupByName(name)!)
  }

  private topicView(topic: TopicRow, viewer: EndpointRow | null): TopicView {
    const now = this.now()
    const sub = viewer ? one<TopicSubRow>(this.sql, `SELECT * FROM topic_subs WHERE topic = ? AND endpoint = ?`, topic.id, viewer.id) : undefined
    const owner = this.byId(topic.owner)
    const steward = viewer === null || this.topicSteward(viewer, topic)
    return {
      topic: this.topicAddress(topic.name),
      owner: owner ? this.address(owner) : topic.owner,
      access: topic.access as TopicAccess,
      publish: topic.publish as TopicPublish,
      retain: topic.retain,
      seq: topic.seq,
      subscribers: one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM topic_subs WHERE topic = ?`, topic.id)!.n + this.topicContactCount(topic),
      created_at: iso(topic.created_at)!,
      last_at: iso(topic.last_at),
      rate_1m: one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM tree_events WHERE tree = ? AND at > ?`, `topic:${topic.id}`, now - 60_000)!.n,
      subscribed: sub !== undefined,
      ...(sub ? { muted: sub.muted === 1, cursor: sub.cursor, behind: Math.max(0, topic.seq - sub.cursor) } : {}),
      may_publish: viewer !== null && this.topicPublisher(topic, viewer),
      ...(steward
        ? {
            members: this.sql
              .all<{ endpoint: string; publish: number }>(`SELECT endpoint, publish FROM topic_members WHERE topic = ? ORDER BY at`, topic.id)
              .flatMap((m) => {
                const row = this.byId(m.endpoint)
                return row ? [{ address: this.address(row), publish: m.publish === 1 }] : []
              }),
          }
        : {}),
    }
  }

  topicCreate(
    actor: ScopeActor,
    params: { topic?: unknown; open?: unknown; publish?: unknown; retain?: unknown; subscribe?: unknown },
    self?: string,
  ): TopicView {
    const me = this.topicActor(actor, self)
    this.needTerminal(actor, me, params.topic, true)
    const name = this.topicName(params.topic)
    if (name.startsWith("obj.")) throw new RelayError("invalid_params", "topic names starting obj. are reserved for objectives")
    const access = params.open === undefined || params.open === false ? "private" : params.open === true ? "all" : topicAccess(params.open)
    const publish = params.publish === undefined ? "subscribers" : topicPublish(params.publish)
    const retain = this.topicRetain(params.retain ?? 0)
    if (params.subscribe !== undefined && typeof params.subscribe !== "boolean") throw new RelayError("invalid_params", "subscribe is true or false")
    if (access !== "private" && this.narrowOnly(actor))
      throw this.scopeRefused(
        actor,
        me,
        { target: this.topicAddress(name), topic: this.topicAddress(name), reason: "narrow-only" },
        "a narrow-only actor creates only private topics",
      )
    const grp = this.topicGroup(me, access)
    if (one(this.sql, `SELECT 1 FROM topics WHERE name = ?`, name))
      throw new RelayError("invalid_params", `topic ${this.topicAddress(name)} exists; pick another name`)
    const count = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM topics`)!.n
    if (count >= this.rates.topicsMax) throw new RelayError("too_large", `${count} topics exist, the most this relay keeps (topicsMax ${this.rates.topicsMax})`)
    const now = this.now()
    return this.tx(() => {
      const id = newId("top", now)
      this.sql.all(
        `INSERT INTO topics (id, name, owner, tree, access, grp, publish, retain, seq, created_at, last_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, 0, ?, NULL)`,
        id,
        name,
        me.id,
        me.kind === "agent" ? (me.tree ?? me.id) : null,
        access,
        grp,
        publish,
        retain,
        now,
      )
      const topic = one<TopicRow>(this.sql, `SELECT * FROM topics WHERE id = ?`, id)!
      if (params.subscribe !== false) this.sql.all(`INSERT INTO topic_subs (topic, endpoint, cursor, muted, at) VALUES (?, ?, 0, 0, ?)`, id, me.id, now)
      this.audit("topic_create", me.id, id, { ...this.actorDetail(actor, me), topic: this.topicAddress(name), access, publish, retain })
      return this.topicView(topic, me)
    })
  }

  private topicRetain(value: unknown): number {
    if (!Number.isInteger(value) || (value as number) < 0) throw new RelayError("invalid_params", "retain is a message count")
    if ((value as number) > this.rates.topicRetainMax)
      throw new RelayError("too_large", `retain ${value} is more than a topic keeps (topicRetainMax ${this.rates.topicRetainMax})`)
    return value as number
  }

  topicAdd(
    actor: ScopeActor,
    params: { topic?: unknown; endpoint?: unknown; publish?: unknown; subscribe?: unknown; remove?: unknown },
    self?: string,
  ): TopicView {
    const me = this.topicActor(actor, self)
    this.needTerminal(actor, me, params.topic, true)
    const topic = this.seenTopic(me, params.topic)
    const target = this.topicTarget(me, params.endpoint)
    const address = this.topicAddress(topic.name)
    const steward = this.topicSteward(me, topic)
    const refused = (reason: string, message: string) =>
      this.scopeRefused(actor, me, { target: address, topic: address, endpoint: this.address(target), reason }, message)
    for (const key of ["publish", "subscribe", "remove"] as const)
      if (params[key] !== undefined && typeof params[key] !== "boolean") throw new RelayError("invalid_params", `${key} is true or false`)
    const now = this.now()
    if (params.remove === true) {
      if (!steward && !this.authority(me, target) && !this.topicBelow(target, me))
        throw refused("no authority", `only ${address}'s owner, its ancestors or an ancestor of ${this.address(target)} removes it`)
      return this.tx(() => {
        this.sql.all(`DELETE FROM topic_members WHERE topic = ? AND endpoint = ?`, topic.id, target.id)
        if (!this.topicAdmits(topic, target)) this.sql.all(`DELETE FROM topic_subs WHERE topic = ? AND endpoint = ?`, topic.id, target.id)
        this.audit("topic_add", me.id, topic.id, { ...this.actorDetail(actor, me), topic: address, endpoint: this.address(target), remove: true })
        return this.topicView(topic, me)
      })
    }
    if (me.kind !== "human" && !this.authority(me, target) && !this.topicBelow(target, me))
      throw refused("no authority", `${this.address(target)} is not below you: an agent adds only the agents it spawned and their descendants`)
    const admitted = this.topicAdmits(topic, target)
    if (!admitted && (!steward || this.narrowOnly(actor)))
      throw refused("outside access", `${this.address(target)} is outside ${address}'s access: only its owner or the owner's ancestors admit it`)
    if (params.publish === true && (!steward || this.narrowOnly(actor)))
      throw refused("not a steward", `only ${address}'s owner or the owner's ancestors let a member publish`)
    return this.tx(() => {
      const was = one<{ publish: number }>(this.sql, `SELECT publish FROM topic_members WHERE topic = ? AND endpoint = ?`, topic.id, target.id)
      const publish = params.publish === undefined ? (was?.publish ?? 0) : params.publish === true ? 1 : 0
      this.sql.all(
        `INSERT OR REPLACE INTO topic_members (topic, endpoint, publish, added_by, at) VALUES (?, ?, ?, ?, ?)`,
        topic.id,
        target.id,
        publish,
        me.id,
        now,
      )
      if (params.subscribe !== false) this.subscribeRow(topic, target, now)
      this.audit("topic_add", me.id, topic.id, { ...this.actorDetail(actor, me), topic: address, endpoint: this.address(target), publish: publish === 1 })
      return this.topicView(topic, me)
    })
  }

  topicOpen(actor: ScopeActor, params: { topic?: unknown; to?: unknown; publish?: unknown; retain?: unknown }, self?: string): TopicView {
    const me = this.topicActor(actor, self)
    this.needTerminal(actor, me, params.topic, true)
    const topic = this.seenTopic(me, params.topic)
    const address = this.topicAddress(topic.name)
    if (!this.topicSteward(me, topic))
      throw this.scopeRefused(
        actor,
        me,
        { target: address, topic: address, reason: "not a steward" },
        `only ${address}'s owner, its ancestors or the human change it`,
      )
    if (params.to === undefined && params.publish === undefined && params.retain === undefined)
      throw new RelayError("invalid_params", "topic_open takes to, publish or retain")
    const access = params.to === undefined ? (topic.access as TopicAccess) : topicAccess(params.to)
    const publish = params.publish === undefined ? (topic.publish as TopicPublish) : topicPublish(params.publish)
    const retain = params.retain === undefined ? topic.retain : this.topicRetain(params.retain)
    const grp = access === topic.access ? topic.grp : this.topicGroup(me, access)
    const widens = !narrowsAccess(topic.access as TopicAccess, access) || (publish === "subscribers" && topic.publish === "restricted")
    if (widens && this.narrowOnly(actor))
      throw this.scopeRefused(actor, me, { target: address, topic: address, reason: "narrow-only" }, "a narrow-only actor only narrows a topic")
    return this.tx(() => {
      this.sql.all(`UPDATE topics SET access = ?, grp = ?, publish = ?, retain = ? WHERE id = ?`, access, grp, publish, retain, topic.id)
      const after = one<TopicRow>(this.sql, `SELECT * FROM topics WHERE id = ?`, topic.id)!
      for (const { endpoint } of this.sql.all<{ endpoint: string }>(`SELECT endpoint FROM topic_subs WHERE topic = ?`, topic.id)) {
        const row = this.byId(endpoint)
        if (!row || !this.topicAdmits(after, row)) this.sql.all(`DELETE FROM topic_subs WHERE topic = ? AND endpoint = ?`, topic.id, endpoint)
      }
      this.dropTopicContacts(after, true)
      this.sql.all(`DELETE FROM topic_retained WHERE topic = ? AND seq <= ?`, topic.id, after.seq - retain)
      this.audit("topic_open", me.id, topic.id, { ...this.actorDetail(actor, me), topic: address, access, publish, retain })
      return this.topicView(after, me)
    })
  }

  topicRm(actor: ScopeActor, params: { topic?: unknown }, self?: string): { removed: string } {
    const me = this.topicActor(actor, self)
    this.needTerminal(actor, me, params.topic, true)
    const topic = this.seenTopic(me, params.topic)
    const address = this.topicAddress(topic.name)
    if (!this.topicSteward(me, topic))
      throw this.scopeRefused(
        actor,
        me,
        { target: address, topic: address, reason: "not a steward" },
        `only ${address}'s owner, its ancestors or the human remove it`,
      )
    this.tx(() => {
      this.dropTopic(topic.id)
      this.audit("topic_rm", me.id, topic.id, { ...this.actorDetail(actor, me), topic: address })
    })
    return { removed: address }
  }

  private dropTopic(id: string): void {
    const topic = one<TopicRow>(this.sql, `SELECT * FROM topics WHERE id = ?`, id)
    if (topic) this.dropTopicContacts(topic, false)
    for (const table of ["topic_subs", "topic_members", "topic_retained"]) this.sql.all(`DELETE FROM ${table} WHERE topic = ?`, id)
    this.sql.all(`DELETE FROM topics WHERE id = ?`, id)
  }

  /** the topics `viewer` may see, or with null every topic (an unscoped observer) */
  topics(viewer: string | null, params: { topic?: unknown } = {}): { topics: TopicView[] } {
    const me = viewer === null ? null : this.mustEndpoint(viewer)
    if (params.topic !== undefined) {
      if (me) return { topics: [this.topicView(this.seenTopic(me, params.topic), me)] }
      const topic = one<TopicRow>(this.sql, `SELECT * FROM topics WHERE name = ?`, this.topicName(params.topic))
      if (!topic) throw new RelayError("not_found", `no topic ${String(params.topic).trim()}`)
      return { topics: [this.topicView(topic, null)] }
    }
    const rows = this.sql.all<TopicRow>(`SELECT * FROM topics ORDER BY name`)
    return {
      topics: rows.filter((t) => me === null || this.topicAdmits(t, me) || this.topicSteward(me, t)).map((t) => this.topicView(t, me)),
    }
  }

  /** every topic with the newest messages it retains as metadata, for a dashboard */
  topicBoard(): TopicBoardRow[] {
    return this.sql.all<TopicRow>(`SELECT * FROM topics ORDER BY name`).map((topic) => ({
      ...this.topicView(topic, null),
      recent: this.sql
        .all<{ from_ep: string; kind: MessageKind; bytes: number; created_at: number }>(
          `SELECT m.from_ep, m.kind, LENGTH(CAST(m.body AS BLOB)) AS bytes, m.created_at FROM topic_retained r JOIN messages m ON m.id = r.message_id WHERE r.topic = ? ORDER BY r.seq DESC LIMIT 5`,
          topic.id,
        )
        .map((m) => ({ from: this.addressOf(m.from_ep), kind: m.kind, bytes: m.bytes, at: iso(m.created_at)! })),
    }))
  }

  /** subscribes `row`, refused past the topic's subscriber cap; an existing subscription is kept as it is */
  private subscribeRow(topic: TopicRow, row: EndpointRow, now: number): { cursor: number; added: boolean } {
    const had = one<TopicSubRow>(this.sql, `SELECT * FROM topic_subs WHERE topic = ? AND endpoint = ?`, topic.id, row.id)
    if (had) return { cursor: had.cursor, added: false }
    this.pruneTopic(topic)
    const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM topic_subs WHERE topic = ?`, topic.id)!.n + this.topicContactCount(topic)
    if (n >= this.rates.topicSubscribers)
      throw new RelayError(
        "too_large",
        `${this.topicAddress(topic.name)} has ${n} subscribers, the most a topic takes (topicSubscribers ${this.rates.topicSubscribers})`,
      )
    this.sql.all(`INSERT INTO topic_subs (topic, endpoint, cursor, muted, at) VALUES (?, ?, ?, 0, ?)`, topic.id, row.id, topic.seq, now)
    return { cursor: topic.seq, added: true }
  }

  /**
   * subscribes the endpoint; `replay` delivers retained messages. `judged` says whether a judge would have to see a message from one endpoint
   * to another: a retained message is never replayed across such a boundary, since its publish was judged only for the audience it had then
   */
  subscribe(
    endpoint: string,
    params: { topic?: unknown; replay?: unknown },
    judged: (from: string, to: string) => boolean = () => false,
  ): { topic: string; cursor: number; replayed: number; seqs: number[] } {
    const me = this.mustEndpoint(endpoint)
    const topic = this.seenTopic(me, params.topic)
    if (!this.topicAdmits(topic, me)) throw new RelayError("not_found", `no topic ${String(params.topic).trim()}`)
    const replay = params.replay
    if (replay !== undefined && typeof replay !== "boolean" && !(Number.isInteger(replay) && (replay as number) >= 1))
      throw new RelayError("invalid_params", "replay is true or a message count")
    const now = this.now()
    return this.tx(() => {
      const { cursor, added } = this.subscribeRow(topic, me, now)
      const from = added ? 0 : cursor
      const after = replay === undefined || replay === false ? null : replay === true ? from : Math.max(0, topic.seq - (replay as number))
      const seqs = after === null ? [] : this.replay(topic, me, after, now, judged)
      if (after !== null) this.sql.all(`UPDATE topic_subs SET cursor = ? WHERE topic = ? AND endpoint = ?`, topic.seq, topic.id, me.id)
      this.audit("topic_sub", me.id, topic.id, { topic: this.topicAddress(topic.name), replayed: seqs.length })
      return { topic: this.topicAddress(topic.name), cursor: after === null ? cursor : topic.seq, replayed: seqs.length, seqs }
    })
  }

  /** delivers the retained messages past `after` that `row` lacks and their publisher may still reach, as long as its inbox takes them */
  private replay(topic: TopicRow, row: EndpointRow, after: number, now: number, judged: (from: string, to: string) => boolean): number[] {
    const seqs: number[] = []
    for (const message of this.sql.all<MessageRow>(
      `SELECT m.* FROM topic_retained r JOIN messages m ON m.id = r.message_id WHERE r.topic = ? AND r.seq > ? AND m.expires_at > ? ORDER BY r.seq`,
      topic.id,
      after,
      now,
    )) {
      const sender = this.byId(message.from_ep)
      if (!sender || sender.id === row.id) continue
      const unverified = sender.kind === "human" && message.sender_tty === 0
      if (this.topicScopeRefusal(sender, row, unverified) !== null || judged(sender.id, row.id)) continue
      if (one(this.sql, `SELECT 1 FROM deliveries WHERE message_id = ? AND endpoint = ?`, message.id, row.id)) continue
      const refusal = this.recipientRefusal(sender, row, message.kind, undefined, now)
      if (refusal?.code === "inbox_full") break
      if (refusal) continue
      seqs.push(this.insertDelivery(message.id, row.id, message.expires_at))
      this.sql.all(`INSERT INTO pair_events (from_ep, to_ep, at) VALUES (?, ?, ?)`, sender.id, row.id, now)
      this.detectPingPong(sender, row)
    }
    return seqs
  }

  unsubscribe(endpoint: string, params: { topic?: unknown }): { unsubscribed: boolean } {
    const me = this.mustEndpoint(endpoint)
    const topic = this.seenTopic(me, params.topic)
    const had = one(this.sql, `SELECT 1 FROM topic_subs WHERE topic = ? AND endpoint = ?`, topic.id, me.id) !== undefined
    if (had) this.sql.all(`DELETE FROM topic_subs WHERE topic = ? AND endpoint = ?`, topic.id, me.id)
    return { unsubscribed: had }
  }

  mute(endpoint: string, params: { topic?: unknown; muted?: unknown }): { topic: string; muted: boolean } {
    const me = this.mustEndpoint(endpoint)
    const topic = this.seenTopic(me, params.topic)
    if (typeof params.muted !== "boolean") throw new RelayError("invalid_params", "muted is true or false")
    const address = this.topicAddress(topic.name)
    if (!one(this.sql, `SELECT 1 FROM topic_subs WHERE topic = ? AND endpoint = ?`, topic.id, me.id))
      throw new RelayError("invalid_params", `you are not subscribed to ${address}`)
    this.sql.all(`UPDATE topic_subs SET muted = ? WHERE topic = ? AND endpoint = ?`, params.muted ? 1 : 0, topic.id, me.id)
    return { topic: address, muted: params.muted }
  }

  private readonly unsettledPublishes = new Map<string, { at: number; counts: Pick<Published, "reached" | "queued" | "refused"> }>()

  /** records a publish's final counts under its client_id, once its hub delivered to contacts, so a repeat answers them */
  settlePublish(from: string, raw: string, result: Published): void {
    const clientId = cleanText(raw, "client_id", 128)
    if (!clientId) return
    const { deliveries: _, contacts: __, ...counts } = result
    try {
      this.sql.all(
        `UPDATE idempotency SET result = ? WHERE from_ep = ? AND client_id = ? AND json_extract(result, '$.id') = ?`,
        JSON.stringify({ ...counts, deliveries: [], duplicate: undefined }),
        from,
        clientId,
        result.id,
      )
      this.unsettledPublishes.delete(result.id)
    } catch (error) {
      const { reached, queued, refused } = result
      this.unsettledPublishes.set(result.id, { at: this.now(), counts: { reached, queued, refused } })
      throw error
    }
  }

  /** the ids of the subscribers a publish from `from` would reach now, as a judge sees them */
  topicAudience(from: string, address: unknown, unverified = false): Set<string> {
    return new Set(this.topicReach(this.mustEndpoint(from), address, unverified).map((row) => row.id))
  }

  /** the subscribers a publish from `sender` would reach, as judgeSubjects counts them: admitted, unmuted, in scope */
  protected topicReach(sender: EndpointRow, address: unknown, unverified = false): EndpointRow[] {
    const topic = this.seenTopic(sender, address)
    return this.subscribersOf(topic, sender).filter((row) => this.topicScopeRefusal(sender, row, unverified) === null)
  }

  /** the unmuted subscribers but `sender`; a subscription the topic no longer admits is dropped */
  private subscribersOf(topic: TopicRow, sender: EndpointRow): EndpointRow[] {
    this.pruneTopic(topic)
    return this.sql
      .all<{ endpoint: string }>(`SELECT endpoint FROM topic_subs WHERE topic = ? AND muted = 0 AND endpoint != ? ORDER BY at, endpoint`, topic.id, sender.id)
      .flatMap(({ endpoint }) => {
        const row = this.byId(endpoint)
        return row ? [row] : []
      })
  }

  /** drops the subscriptions, muted ones too, of endpoints the topic no longer admits */
  private pruneTopic(topic: TopicRow): void {
    this.dropTopicContacts(topic, true)
    const dropped = this.sql
      .all<{ endpoint: string }>(`SELECT endpoint FROM topic_subs WHERE topic = ?`, topic.id)
      .filter(({ endpoint }) => {
        const row = this.byId(endpoint)
        return !row || !this.topicAdmits(topic, row)
      })
      .map(({ endpoint }) => endpoint)
    if (dropped.length)
      this.sql.all(`DELETE FROM topic_subs WHERE topic = ? AND endpoint IN (SELECT value FROM json_each(?))`, topic.id, JSON.stringify(dropped))
  }

  /** {@link pruneTopic} on every topic: after a change of groups or placement that can end an admission */
  protected pruneTopics(): void {
    for (const topic of this.sql.all<TopicRow>(`SELECT * FROM topics WHERE id IN (SELECT DISTINCT topic FROM topic_subs)`)) this.pruneTopic(topic)
  }

  /**
   * one message to every unmuted subscriber of a topic but the publisher: the send's own checks once, then scope, pair limits, policy and
   * inbox capacity per subscriber, where a refusal counts for that subscriber alone
   */
  publish(
    from: string,
    params: SendParams,
    origin: { tty?: boolean; unverified?: boolean; release?: HoldRelease } = {},
    admit: (to: string) => boolean = () => true,
  ): Published {
    if ("link" in params) throw new RelayError("invalid_params", "link is set by the relay, not the sender")
    if (Array.isArray(params.to)) throw new RelayError("invalid_params", "a publish goes to one topic")
    const { sender, senderTty, unverified, now, clientId, body, bytes, kind, dataClass, mime, ttl, attachments } = this.sendFields(from, params, origin)
    if (params.require_reply !== undefined) throw new RelayError("invalid_params", "a publish requires no reply: ask the agent whose answer you need")
    if (params.live !== undefined) throw new RelayError("invalid_params", "live goes only on a send")
    if (kind === "reply" || params.reply_to !== undefined)
      throw new RelayError("invalid_params", "a publish is not a reply: answer a published message with a reply to its publisher")
    if (typeof params.to === "string" && /#obj\./.test(params.to)) throw new RelayError("invalid_params", "objectives topics are published by the relay alone")
    const topic = this.seenTopic(sender, params.to)
    const address = this.topicAddress(topic.name)
    if (!this.topicPublisher(topic, sender)) {
      if (!this.topicAdmits(topic, sender)) throw new RelayError("not_found", `no topic ${address}`)
      throw this.refuse(
        from,
        "scope_refused",
        `${address} is publish-restricted: only its owner, the owner's ancestors and members added with publish post to it`,
        undefined,
        { topic: address },
      )
    }
    const requestedThread = this.threadRef(from, cleanText(params.thread, "thread", 64))
    const payloadHash = this.hash(
      JSON.stringify([`topic:${topic.id}`, body, kind, requestedThread, dataClass, attachments.map((a) => a.path).sort(), mime, ttl]),
    )
    if (clientId) {
      const seen = one<{ result: string; payload_hash: string; created_at: number }>(
        this.sql,
        `SELECT result, payload_hash, created_at FROM idempotency WHERE from_ep = ? AND client_id = ?`,
        from,
        clientId,
      )
      if (seen && seen.created_at >= now - LIMITS.idempotencyS * 1000) {
        if (seen.payload_hash !== payloadHash) throw new RelayError("invalid_params", `client_id ${clientId} was already used for a different message`)
        const stored = JSON.parse(seen.result) as Published & { pending_at?: number; pending_contacts?: number }
        const { pending_at: pendingAt, pending_contacts: waiting, ...result } = stored
        const settled = this.unsettledPublishes.get(result.id)
        if (settled) {
          Object.assign(result, settled.counts)
          try {
            this.settlePublish(from, clientId, result)
          } catch {}
        } else {
          if (pendingAt !== undefined && pendingAt > now - PUBLISH_SETTLE_MS)
            throw new RelayError("rate_limited", `the publish under client_id ${clientId} is still reaching subscribers of other accounts`, 1)
          result.refused += waiting ?? 0
        }
        if (origin.release) this.tx(origin.release.resolve)
        return { ...result, duplicate: true }
      }
    }
    const { thread, hop } = this.chain(sender, senderTty, undefined, requestedThread, now, [address], { topic: address })
    const tree = sender.tree ?? sender.id
    if (sender.kind === "agent") this.treeGuard(sender, tree, 1, now, [address], { topic: address })
    if (Number.isFinite(this.rates.topicPerMinute)) {
      const recent = one<{ n: number; first: number | null }>(
        this.sql,
        `SELECT COUNT(*) AS n, MIN(at) AS first FROM tree_events WHERE tree = ? AND at > ?`,
        `topic:${topic.id}`,
        now - 60_000,
      )!
      if (recent.n >= this.rates.topicPerMinute)
        throw this.refuse(
          from,
          "rate_limited",
          `${this.rates.topicPerMinute} messages to ${address} in 60 s`,
          Math.max(1, Math.ceil(((recent.first ?? now) + 60_000 - now) / 1000)),
          { to: [address], topic: address, limit: this.rates.topicPerMinute, window_s: 60 },
        )
    }
    const accepted: EndpointRow[] = []
    const refusals: { row: EndpointRow; code: RelayError["code"] }[] = []
    for (const row of this.subscribersOf(topic, sender)) {
      if (this.topicScopeRefusal(sender, row, unverified) !== null) {
        refusals.push({ row, code: sender.kind === "agent" && this.authority(sender, row) ? "scope_refused" : "not_found" })
        continue
      }
      if (!admit(row.id)) {
        refusals.push({ row, code: "judge_refused" })
        continue
      }
      const refusal = this.recipientRefusal(sender, row, kind, undefined, now)
      if (refusal) refusals.push({ row, code: refusal.code })
      else accepted.push(row)
    }
    return this.tx(() => {
      origin.release?.resolve()
      const external = this.topicContacts(topic, sender)
      const id = newId("msg", now)
      const expires = now + ttl * 1000
      const seq = topic.seq + 1
      this.sql.all(
        `INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, link_parent, via, topic_seq)
         VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?, ?)`,
        id,
        thread,
        kind,
        from,
        address,
        body,
        mime,
        dataClass,
        JSON.stringify(attachments.map((a) => ({ kind: "path", path: a.path }))),
        hop,
        now,
        expires,
        senderTty,
        address,
        seq,
      )
      this.sql.all(`UPDATE topics SET seq = ?, last_at = ? WHERE id = ?`, seq, now, topic.id)
      const deliveries: SendResult["deliveries"] = []
      let queued = 0
      for (const recipient of accepted) {
        const dseq = this.insertDelivery(id, recipient.id, expires)
        this.sql.all(`INSERT INTO pair_events (from_ep, to_ep, at) VALUES (?, ?, ?)`, from, recipient.id, now)
        const view = this.view(recipient)
        const hibernated = view.presence === "hibernated"
        const asleep = view.presence === "offline" || hibernated
        if (asleep) queued++
        deliveries.push({
          endpoint: recipient.id,
          address: view.address,
          seq: dseq,
          offline: view.presence === "offline",
          ...(asleep ? { queued: true } : {}),
          last_seen: view.last_seen,
        })
      }
      this.sql.all(
        `UPDATE topic_subs SET cursor = ? WHERE topic = ? AND endpoint IN (SELECT value FROM json_each(?))`,
        seq,
        topic.id,
        JSON.stringify([from, ...accepted.map((r) => r.id)]),
      )
      if (sender.kind === "agent") this.sql.all(`INSERT INTO tree_events (tree, at) VALUES (?, ?)`, tree, now)
      this.sql.all(`INSERT INTO tree_events (tree, at) VALUES (?, ?)`, `topic:${topic.id}`, now)
      if (topic.retain > 0) {
        this.sql.all(`INSERT INTO topic_retained (topic, seq, message_id) VALUES (?, ?, ?)`, topic.id, seq, id)
        this.sql.all(`DELETE FROM topic_retained WHERE topic = ? AND seq <= ?`, topic.id, seq - topic.retain)
      }
      const named = refusals.filter(
        ({ row }) => (sender.kind === "human" && !unverified) || (sender.kind === "agent" && (this.sees(sender, row) || this.authority(sender, row))),
      )
      const result = {
        id,
        thread,
        hop,
        topic: address,
        seq,
        reached: accepted.length - queued,
        queued,
        refused: refusals.length + external.refused,
        ...(named.length ? { refusals: named.map(({ row, code }) => ({ address: this.address(row), code })) } : {}),
        deliveries,
        ...(external.contacts.length ? { contacts: external.contacts } : {}),
      }
      if (clientId) {
        this.sql.all(
          `INSERT OR REPLACE INTO idempotency (from_ep, client_id, payload_hash, result, created_at) VALUES (?, ?, ?, ?, ?)`,
          from,
          clientId,
          payloadHash,
          JSON.stringify({
            ...result,
            deliveries: [],
            contacts: undefined,
            ...(external.contacts.length ? { pending_at: now, pending_contacts: external.contacts.reduce((n, c) => n + c.endpoints.length, 0) } : {}),
          }),
          now,
        )
      }
      this.audit("publish", from, id, {
        topic: address,
        kind,
        bytes,
        hop,
        thread,
        data_class: dataClass,
        reached: result.reached,
        queued,
        refused: refusals.length + external.refused,
        ...(refusals.length ? { codes: [...new Set(refusals.map((r) => r.code))] } : {}),
      })
      for (const recipient of accepted) this.detectPingPong(sender, recipient)
      origin.release?.remember(result)
      return result
    })
  }

  // internals

  /** addresses by id, each read when first asked */
  private names(): { get(id: string): string | undefined } {
    const known = new Map<string, string | undefined>()
    return {
      get: (id) => {
        if (!known.has(id)) {
          const row = this.byId(id)
          known.set(id, row ? this.address(row) : undefined)
        }
        return known.get(id)
      },
    }
  }

  protected subject(row: EndpointRow): PolicySubject {
    const subject = this.plainSubject(row)
    return row.kind === "agent" ? { ...subject, scope: this.scopeSubject(row) } : subject
  }

  private plainSubject(row: EndpointRow): PolicySubject {
    return { handle: row.kind === "human" ? "" : row.handle, harness: row.harness, kind: row.kind, labels: JSON.parse(row.labels) as Record<string, string> }
  }

  /** messages between two endpoints, both ways, in the burst window */
  private pairBurst(a: string, b: string, now: number): { n: number; first: number | null } {
    return one<{ n: number; first: number | null }>(
      this.sql,
      `SELECT COUNT(*) AS n, MIN(at) AS first FROM pair_events WHERE ((from_ep = ? AND to_ep = ?) OR (from_ep = ? AND to_ep = ?)) AND at > ?`,
      a,
      b,
      b,
      a,
      now - LIMITS.pairBurstWindowS * 1000,
    )!
  }

  /** a pair's live loop and rate limits, for why() */
  private pairLimits(a: EndpointRow, b: EndpointRow): { held: boolean; lines: string[]; pair?: NonNullable<WhyResult["pair"]> } {
    const now = this.now()
    const [first, second] = [this.address(a), this.address(b)]
    const pair: NonNullable<WhyResult["pair"]> = {}
    const lines: string[] = []
    const blocked = one<{ until: number }>(this.sql, `SELECT until FROM blocks WHERE pair = ? AND until > ?`, pairKey(a.id, b.id), now)
    if (blocked) {
      pair.paused_until = iso(blocked.until)!
      lines.push(`paused until ${pair.paused_until}: ${first} and ${second} went back and forth too often`)
    }
    const burst = Number.isFinite(this.rates.pairBurst) ? this.pairBurst(a.id, b.id, now) : { n: 0, first: null }
    if (burst.n >= this.rates.pairBurst) {
      pair.burst = { n: burst.n, limit: this.rates.pairBurst, window_s: LIMITS.pairBurstWindowS }
      lines.push(`burst: ${burst.n} messages between ${first} and ${second} in ${LIMITS.pairBurstWindowS} s (limit ${this.rates.pairBurst})`)
    }
    const rows = this.sql.all<{ at: number; endpoint: string; detail: string }>(
      `SELECT at, endpoint, detail FROM audit WHERE event = 'refuse' AND endpoint IN (?, ?) ORDER BY id DESC LIMIT 500`,
      a.id,
      b.id,
    )
    for (const row of rows) {
      const detail = JSON.parse(row.detail) as { code?: string; message?: string; to?: unknown }
      const other = row.endpoint === a.id ? second : first
      if ((detail.code !== "loop_guard" && detail.code !== "rate_limited") || !Array.isArray(detail.to) || !detail.to.includes(other)) continue
      pair.refused = { at: iso(row.at)!, code: detail.code, message: String(detail.message ?? "") }
      lines.push(`last refused ${pair.refused.at}: ${detail.code}: ${pair.refused.message}`)
      break
    }
    return { held: blocked !== undefined || pair.burst !== undefined, lines, ...(lines.length ? { pair } : {}) }
  }

  private detectPingPong(a: EndpointRow, b: EndpointRow): void {
    if (a.id === b.id || !Number.isFinite(this.rates.pingPongAlternations)) return
    const now = this.now()
    const events = this.sql.all<{ from_ep: string }>(
      `SELECT from_ep FROM pair_events WHERE ((from_ep = ? AND to_ep = ?) OR (from_ep = ? AND to_ep = ?)) AND at > ? ORDER BY at, rowid`,
      a.id,
      b.id,
      b.id,
      a.id,
      now - this.rates.pingPongWindowS * 1000,
    )
    let alternations = 0
    for (let i = 1; i < events.length; i++) if (events[i]!.from_ep !== events[i - 1]!.from_ep) alternations++
    if (alternations < this.rates.pingPongAlternations) return
    const until = now + this.rates.pingPongBlockS * 1000
    this.sql.all(`INSERT OR REPLACE INTO blocks (pair, until) VALUES (?, ?)`, pairKey(a.id, b.id), until)
    this.sql.all(`DELETE FROM pair_events WHERE (from_ep = ? AND to_ep = ?) OR (from_ep = ? AND to_ep = ?)`, a.id, b.id, b.id, a.id)
    this.audit("loop_guard", a.id, null, { with: this.address(b), alternations, until: iso(until) })
    this.notice(
      `relay paused messages between ${this.address(a)} and ${this.address(b)} for ${this.rates.pingPongBlockS / 60} minutes: they went back and forth ${alternations} times in ${this.rates.pingPongWindowS / 60} minutes.`,
    )
  }

  /** a status message from the relay itself, into the human inbox unless `to` names another endpoint */
  private notice(text: string, to?: EndpointRow): void {
    this.post(this.byHandle(SYSTEM_HANDLE)!, to ?? this.byHandle(HUMAN_HANDLE)!, text, { kind: "status", thread: newId("thr", this.now()) })
  }

  /** one plain text message from `from` straight into `to`'s inbox, past every send check: the relay's notices and a spawn's handback */
  private post(
    from: EndpointRow,
    to: EndpointRow,
    text: string,
    options: { kind: MessageKind; thread: string; hop?: number; replyTo?: string },
  ): { id: string; seq: number } {
    const now = this.now()
    const id = newId("msg", now)
    const expires = now + LIMITS.ttlDefaultS * 1000
    this.sql.all(
      `INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, 'text/plain', 'public', '[]', ?, ?, ?)`,
      id,
      options.thread,
      options.replyTo ?? null,
      options.kind,
      from.id,
      this.address(to),
      text,
      options.hop ?? 0,
      now,
      expires,
    )
    return { id, seq: this.insertDelivery(id, to.id, expires) }
  }

  /** inserts one delivery and returns its seq; a subclass that hands out seqs elsewhere too keeps them in one space here */
  protected insertDelivery(messageId: string, endpoint: string, expiresAt: number): number {
    const seq = one<{ seq: number }>(
      this.sql,
      `INSERT INTO deliveries (message_id, endpoint, expires_at) VALUES (?, ?, ?) RETURNING seq`,
      messageId,
      endpoint,
      expiresAt,
    )!.seq
    this.mailed(endpoint)
    return seq
  }

  /** a message was queued into `endpoint`'s inbox: it counts as the endpoint's activity */
  protected mailed(endpoint: string): void {
    this.sql.all(`UPDATE endpoints SET mail_at = ? WHERE id = ?`, this.now(), endpoint)
  }

  /** an agent's last activity: its claim, a call or connection, a hook, a read or a message queued to it */
  protected activeAt(row: EndpointRow): number {
    return Math.max(row.created_at, row.last_seen ?? 0, row.hook_seen ?? 0, row.last_received_at ?? 0, row.mail_at ?? 0)
  }

  /** an agent with no activity for historicAfterS; never the human or the relay */
  protected historic(row: EndpointRow, now: number): boolean {
    return row.kind === "agent" && Number.isFinite(this.historicAfterS) && now - this.activeAt(row) >= this.historicAfterS * 1000
  }

  /** a RelayError, audited with its message and `detail`: never a message body */
  protected refuse(endpoint: string, code: RelayError["code"], message: string, retryAfterS?: number, detail: Record<string, unknown> = {}): RelayError {
    this.audit("refuse", endpoint, null, { code, message, ...detail, ...(retryAfterS ? { retry_after_s: retryAfterS } : {}) })
    return new RelayError(code, message, retryAfterS)
  }

  protected audit(event: string, endpoint: string | null, ref: string | null, detail: Record<string, unknown>): void {
    this.sql.all(`INSERT INTO audit (at, event, endpoint, ref, detail) VALUES (?, ?, ?, ?, ?)`, this.now(), event, endpoint, ref, JSON.stringify(detail))
  }

  /** {@link audit}, skipping a row identical to one written within REFUSAL_DEDUPE_S, as a client retrying a refused claim or send repeats it */
  protected auditOnce(event: string, endpoint: string | null, detail: Record<string, unknown>): void {
    if (!this.repeated(`${event}\n${endpoint ?? ""}\n${JSON.stringify(detail)}`)) this.audit(event, endpoint, null, detail)
  }

  private repeated(key: string): boolean {
    const now = this.now()
    const last = this.noise.get(key)
    if (last !== undefined && now - last < REFUSAL_DEDUPE_S * 1000) return true
    if (this.noise.size >= 4096) this.noise.clear()
    this.noise.set(key, now)
    return false
  }

  /** the row an address names, or undefined */
  private lookup(address: string): EndpointRow | undefined {
    try {
      return this.resolve(address)
    } catch (error) {
      if (error instanceof RelayError) return undefined
      throw error
    }
  }

  /** the user parts an address of this core may carry */
  protected addressUsers(): string[] {
    return [this.user, ...LOCAL_USERS]
  }

  /** whether a row is this host's own or of one of the member's own other machines, not another member's or account's */
  protected ownMemberRow(_row: EndpointRow): boolean {
    return true
  }

  /** whether the row is this host's own, the only rows with a tree, groups, rules and caps here */
  protected localRow(_row: EndpointRow): boolean {
    return true
  }

  private retireStale(id: string): void {
    this.sql.all(`DELETE FROM aliases WHERE endpoint = ?`, id)
    this.sql.all(
      `UPDATE endpoints SET ${RESET_REPORTS}, handle = ?, process_key = NULL, session = NULL, session_key = NULL WHERE id = ?`,
      `${GONE_PREFIX}${id}`,
      id,
    )
    this.objIdentityChanged([id])
    this.objRelease(id)
    this.dropPeek(id)
  }

  private aliasTarget(handle: string): string | undefined {
    return one<{ endpoint: string }>(this.sql, `SELECT endpoint FROM aliases WHERE handle = ?`, handle)?.endpoint
  }

  protected localHandle(handle: string, message: boolean): EndpointRow | undefined {
    if (handle === "") return this.byHandle(HUMAN_HANDLE)
    if (!validHandle(handle)) return undefined
    const direct = this.byHandle(handle)
    if (direct || !message) return direct
    const id = this.aliasTarget(handle)
    const row = id ? this.byId(id) : undefined
    return row && localAgent(row) ? row : undefined
  }

  protected resolve(address: unknown, message = false): EndpointRow {
    if (typeof address !== "string" || !address.trim()) throw new RelayError("invalid_params", "an address is user/handle, or a handle")
    const text = address.trim()
    const slash = text.indexOf("/")
    const user = slash === -1 ? null : text.slice(0, slash)
    const handle = slash === -1 ? text : text.slice(slash + 1)
    if (user !== null && !isLocalUser(user) && user !== this.user) throw unreachable(text)
    const row = this.localHandle(handle, message)
    if (!row) throw unreachable(text)
    return row
  }

  protected mustEndpoint(id: string): EndpointRow {
    const row = this.byId(id)
    if (!row) throw new RelayError("unauthorized", "this connection has no endpoint")
    return row
  }

  protected byId(id: string): EndpointRow | undefined {
    const memo = this.passMemo
    if (memo?.rows.has(id)) return memo.rows.get(id)
    const row = one<EndpointRow>(this.sql, `SELECT * FROM endpoints WHERE id = ?`, id)
    if (memo && this.passMemo === memo) memo.rows.set(id, row)
    return row
  }

  /** {@link scopeNode}, once per row in a read pass */
  private nodeOf(row: EndpointRow): ScopeNode {
    const memo = this.passMemo
    const hit = memo?.nodes.get(row.id)
    if (hit) return hit
    const node = this.scopeNode(row)
    if (memo && this.passMemo === memo && !memo.nodes.has(row.id)) memo.nodes.set(row.id, node)
    return node
  }

  /** {@link subject}, once per row in a read pass */
  private subjectOf(row: EndpointRow): PolicySubject {
    const memo = this.passMemo
    const hit = memo?.subjects.get(row.id)
    if (hit) return hit
    const subject = this.subject(row)
    if (memo && this.passMemo === memo) memo.subjects.set(row.id, subject)
    return subject
  }

  protected byHandle(handle: string): EndpointRow | undefined {
    return one<EndpointRow>(this.sql, `SELECT * FROM endpoints WHERE handle = ?`, handle)
  }

  protected address(row: EndpointRow): string {
    if (row.handle.startsWith(GONE_PREFIX)) return `${this.user}/${row.handle}`
    if (row.handle === HUMAN_HANDLE) return `${this.user}/`
    if (row.handle === SYSTEM_HANDLE) return `${this.user}/relay`
    return `${this.user}/${row.handle}`
  }

  /** Search and its wider probe render every row at the same time. A parent outside `shown` is null. */
  protected view(row: EndpointRow, shown?: Shown, now?: number): EndpointView {
    const at = now ?? this.now()
    const presence = this.presence(row, at)
    const via = this.viaFor(row)
    return {
      id: row.id,
      ...(via ? { runner: { name: via.runner, ...(via.ref ? { ref: via.ref } : {}), ...(via.attach ? { attach: via.attach } : {}) } } : {}),
      address: this.address(row),
      kind: row.kind,
      harness: row.harness,
      model: row.model,
      cwd: row.cwd,
      labels: JSON.parse(row.labels) as Record<string, string>,
      title: row.title ?? null,
      presence,
      status: row.status_state ? { state: row.status_state, note: row.status_note ?? "" } : null,
      last_seen: iso(row.last_seen),
      ...(row.kind === "agent"
        ? {
            ...this.placeView(row, shown),
            wake: row.hibernate ? (`hook:${row.hibernate}` as const) : (wakeOf(row) ?? this.rootWake(row, at)?.wake ?? null),
            active_at: iso(this.activeAt(row)),
            ...(this.historic(row, at) ? { historic: true as const } : {}),
          }
        : {}),
      ...((row.hibernate || brokerWake(row)) && row.wake_note ? { wake_failed: row.wake_note.replace(/^wake_failed: /, "") } : {}),
      ...((row.hibernate || brokerWake(row)) && row.wake_declined ? { wake_declined: row.wake_declined } : {}),
      ...(revivable(row) ? { revivable: true as const } : {}),
      ...this.objectiveView(row, now),
    }
  }

  private placeView(row: EndpointRow, shown?: Shown): Pick<EndpointView, "parent" | "depth" | "scope"> {
    const parent = row.parent_ep && (!shown || shown.has(row.parent_ep)) ? this.byId(row.parent_ep) : undefined
    const across = !parent && row.parent_ep === null && row.parent_addr ? this.linkedParent(row, shown) : null
    return { parent: parent ? this.address(parent) : across, depth: row.depth ?? 0, scope: presetOf(this.nodeOf(row), this.defaults().symmetric) }
  }

  /** the presence an endpoint shows ({@link shownPresence}): an in-process subagent whose root's waker it reaches ({@link rootWake}) is at least idle */
  private presence(row: EndpointRow, now: number): Presence {
    const presence = shownPresence(row, now)
    return presence === "offline" && this.rootWake(row, now) ? "idle" : presence
  }

  /**
   * the wake of the root a message to `row`, one of its in-process subagents, reaches, with the subagent's id: while the subagent belongs to
   * the root's current session (`sub:<id>:<root session>`) and has no live wake of its own, and the root has a wake with a live waker and is
   * not hibernated
   */
  private rootWake(row: EndpointRow, now: number): { root: EndpointRow; id: string; wake: Wake } | null {
    if (row.kind !== "agent" || row.parent_ep === null || !row.session?.startsWith("sub:") || waking(row, now) || !this.localRow(row)) return null
    const id = row.session.slice(4, row.session.indexOf(":", 4))
    const root = this.byId(row.parent_ep)
    if (!root || root.hibernate !== null || !waking(root, now) || row.session !== `sub:${id}:${root.session ?? root.id}`.slice(0, 128)) return null
    return { root, id, wake: wakeOf(root)! }
  }

  /** the root whose waker a delivery to `endpoint` reaches: `endpoint` is an idle (`done`) in-process subagent of it ({@link rootWake}) */
  wakesRoot(endpoint: string): string | null {
    const row = this.byId(endpoint)
    return row?.status_state === "done" ? (this.rootWake(row, this.now())?.root.id ?? null) : null
  }

  /** the in-process subagents' endpoints under `root` */
  subagentsOf(root: string): string[] {
    return this.sql
      .all<{ id: string }>(`SELECT id FROM endpoints WHERE parent_ep = ? AND kind = 'agent' AND substr(session, 1, 4) = 'sub:'`, root)
      .map((row) => row.id)
  }

  // objectives

  private objIdentityRevision = 0
  private objEngine: Objectives | null = null
  private objOut: ObjOutbox = { deliveries: [], events: [], chats: [] }
  static readonly OBJ_RETRY_MS = 1000
  private readonly objFailures = new WeakMap<object, { attempts: number; countedAt: number }>()

  protected objIdentityChanged(endpoints: string[]): void {
    if (!endpoints.length || !this.objReviews()) return
    this.objIdentityRevision++
    const events = this.objectives.identityChanged(endpoints)
    for (const event of events) this.objOut.events.push(event)
  }

  protected objControllerChanged(id: string): void {
    if (!this.objReviews()) return
    this.objIdentityRevision++
    for (const event of this.objectives.controllerChanged(id)) this.objOut.events.push(event)
  }

  protected objDescendants(endpoints: string[]): string[] {
    return this.sql
      .all<{ id: string }>(
        `WITH RECURSIVE below(id) AS (
        SELECT id FROM endpoints WHERE parent_ep IN (SELECT value FROM json_each(?))
        UNION SELECT e.id FROM endpoints e JOIN below b ON e.parent_ep = b.id
      ) SELECT id FROM below`,
        JSON.stringify(endpoints),
      )
      .map((r) => r.id)
  }

  protected objReviewPass(ids: string[], check: () => void): void {
    this.pass(() => {
      const principals = JSON.stringify(ids)
      this.known(
        this.sql.all<EndpointRow>(
          `SELECT * FROM endpoints WHERE id IN (
          WITH RECURSIVE path(id) AS (
            SELECT value FROM json_each(?)
            UNION SELECT e.parent_ep FROM endpoints e JOIN path p ON e.id = p.id WHERE e.parent_ep IS NOT NULL
          ) SELECT id FROM path
        )`,
          principals,
        ),
      )
      const admins = new Map<string, AdminScope[]>(ids.map((id) => [id, []]))
      for (const grant of this.sql.all<AdminScope & { subject: string }>(
        `SELECT subject, scope_kind, scope, scope_id FROM admins WHERE revoked_at IS NULL AND subject IN (SELECT value FROM json_each(?))`,
        principals,
      ))
        admins.get(grant.subject)!.push(grant)
      this.passMemo!.admins = admins
      check()
    })
  }

  /** policy groups can select runtime groups and whole fleets. Only grants bound to the current group count. */
  private groupAuthorityChange(endpoint?: string, rename = false): (() => void) | undefined {
    if (!this.objReviews()) return
    const grants = this.sql.all<{ subject: string; scope: string; scope_id: string }>(
      "SELECT subject, scope, scope_id FROM admins WHERE scope_kind = 'group' AND revoked_at IS NULL AND scope_id IS NOT NULL ORDER BY subject",
    )
    if (!grants.length) return
    const rows = endpoint ? undefined : this.agentRows()
    const ids = endpoint ? [endpoint, ...(rename ? this.objDescendants([endpoint]) : [])] : rows!.map((row) => row.id)
    const snapshot = () =>
      this.pass(() => {
        const active = grants.filter((g) => this.grantedOn(g))
        const out = new Map<string, string>()
        if (!active.length) return out
        if (rows) this.known(rows)
        for (const id of ids) {
          const row = this.byId(id)
          if (!row) continue
          const groups = this.scopeSubject(row).groups
          const admins = new Set(active.filter((g) => g.subject !== id && groups.includes(g.scope)).map((g) => g.subject))
          if (admins.size) out.set(id, JSON.stringify([...admins]))
        }
        return out
      })
    const before = snapshot()
    return () => {
      const after = snapshot()
      this.objIdentityChanged(ids.filter((id) => before.get(id) !== after.get(id)))
    }
  }

  /** this core's objectives engine: local spaces on a broker, the org's on a hub */
  get objectives(): Objectives {
    if (!this.objEngine) this.objEngine = new Objectives(this.sql, this.tx, this.objHost(), this.objLimits())
    return this.objEngine
  }

  /** the objectives limits this host configured over the defaults */
  protected objLimits(): Partial<ObjLimits> {
    return {}
  }

  /** what objectives renders as its home: `local` on a broker, the account handle on a hub */
  protected objHome(): string {
    return "local"
  }

  protected objIsHome(segment: string): boolean {
    return segment === "local" || segment === "me" || segment === this.user
  }

  /** a principal view: an endpoint here; a hub adds its members */
  objPrincipal(id: string): ObjPrincipalView | null {
    const row = this.byId(id)
    if (!row) return null
    if (row.handle.startsWith(GONE_PREFIX)) return { id, kind: row.kind, address: null, name: "gone" }
    return {
      id,
      kind: row.kind,
      address: this.address(row),
      name: row.kind === "human" ? this.user : row.kind === "system" ? "relay" : row.handle,
      ...(row.kind === "agent"
        ? {
            presence: this.presence(row, this.now()),
            harness: row.harness,
            status: row.status_state ? { state: row.status_state, note: row.status_note ?? "" } : null,
          }
        : {}),
    }
  }

  protected objResolve(input: string, _caller?: ObjCaller): string | null {
    return this.byId(input)?.id ?? this.lookup(input)?.id ?? null
  }

  /** whether a principal is a steward of the home: here the human */
  protected objSteward(principal: string): boolean {
    return this.byId(principal)?.kind === "human"
  }

  /** the spawn ancestors objectives passes a tree member's role down from (SPEC 21.6) */
  protected objAncestors(row: EndpointRow): string[] {
    return this.ancestorsOf(row)
  }

  protected objMyAgents(_caller: ObjCaller): string[] | "all" {
    return "all"
  }

  protected objReviews(): boolean {
    return this.objHome() === "local"
  }

  protected sqliteReviewGuards(): boolean {
    return true
  }

  protected objHumanCount(): number {
    return 1
  }

  protected objController(id: string): string | null {
    if (!this.objReviews()) return null
    const row = this.byId(id)
    if (!row || !this.localRow(row)) return null
    return row.kind === "human" ? id : row.kind === "agent" ? this.humanId() : null
  }

  protected objVerifiedRoot(id: string): boolean {
    const row = this.byId(id)
    return (
      this.objReviews() && row?.kind === "agent" && !row.handle.startsWith(GONE_PREFIX) && row.depth === 0 && row.parent_ep === null && row.parent_addr === null
    )
  }

  objParts(): readonly string[] {
    return objParts(this.objectives.reviewsEnabled)
  }

  protected objHost(): ObjHost {
    return {
      home: () => this.objHome(),
      sqliteReviewGuards: this.sqliteReviewGuards(),
      isHome: (segment) => this.objIsHome(segment),
      now: () => this.now(),
      hash: (value) => this.hash(value),
      principal: (id) => this.objPrincipal(id),
      reviews: this.objReviews(),
      humanCount: () => this.objHumanCount(),
      identityRevision: () => this.objIdentityRevision,
      descendants: (ids) => this.objDescendants(ids),
      reviewPass: (ids, check) => this.objReviewPass(ids, check),
      controller: (id) => this.objController(id),
      verifiedRoot: (id) => this.objVerifiedRoot(id),
      resolve: (input, caller) => this.objResolve(input, caller),
      ancestors: (ep) => {
        const row = this.byId(ep)
        return row ? this.objAncestors(row) : []
      },
      authority: (a, b) => {
        const w = this.byId(a)
        const d = this.byId(b)
        return !!w && !!d && w.kind === "agent" && this.authority(w, d)
      },
      steward: (principal) => this.objSteward(principal),
      myAgents: (caller) => this.objMyAgents(caller),
      secret: (text) => findSecret(text),
      deliver: (d) => this.objDeliver(d),
      emit: (e) => this.objOut.events.push(e),
      endpoint: (id) => this.objEndpoint(id),
      request: (d) => this.objRequest(d),
      redact: (text) => redactSecrets(text),
      startChat: (chat) => this.objOut.chats.push({ start: chat }),
      endChat: (chat) => this.objOut.chats.push({ end: chat }),
      chatMessage: (m) => this.objOut.chats.push({ message: m }),
      purgeThread: (thread) => this.objPurgeThread(thread),
    }
  }

  /** the objectives caller an actor is: the human at a terminal is a steward; an observer reads only */
  objCaller(actor: ScopeActor | null): ObjCaller {
    if (actor === null) return { principal: this.humanId(), kind: "human", steward: true, readOnly: true }
    if (actor.kind === "human") return { principal: this.humanId(), kind: "human", steward: actor.tty }
    const row = this.mustEndpoint(actor.id)
    if (row.kind === "human") return { principal: row.id, kind: "human", steward: false }
    return { principal: row.id, kind: "agent", steward: false, ...(actor.auth === "lineage" ? { readOnly: true } : {}) }
  }

  /** whether an endpoint still stands for its connection: present and not retired */
  objEndpointLive(id: string): boolean {
    return this.byId(id)?.handle.startsWith(GONE_PREFIX) === false
  }

  /** runs an `obj_*` method as a caller the host authenticated itself (a hub's member) */
  objCallAs(caller: ObjCaller, method: string, params: Record<string, unknown>): unknown {
    return this.objectives.call(caller, method, params ?? {})
  }

  /** runs an `obj_*` method; the deliveries and events it made wait in {@link takeObjOutbox} */
  objCall(actor: ScopeActor | null, method: string, params: Record<string, unknown>): unknown {
    return this.objectives.call(this.objCaller(actor), method, params ?? {})
  }

  private objOutMarks(): [number, number, number] {
    return this.objOut ? [this.objOut.deliveries.length, this.objOut.events.length, this.objOut.chats.length] : [0, 0, 0]
  }

  /** a rolled back transaction takes back the messages and events it queued */
  private objOutRollback([deliveries, events, chats]: [number, number, number]): void {
    if (!this.objOut) return
    this.objOut.deliveries.length = Math.min(this.objOut.deliveries.length, deliveries)
    this.objOut.events.length = Math.min(this.objOut.events.length, events)
    this.objOut.chats.length = Math.min(this.objOut.chats.length, chats)
  }

  /** takes a chat turn's frames out of the outbox until its message is sent: a turn whose send fails reaches no watcher */
  objHoldTurns(chat: string, seq: unknown): ObjOutbox["chats"] {
    const held = this.objOut.chats.filter((c) => "message" in c && c.message.chat === chat && c.message.message.seq === seq)
    this.objOut.chats = this.objOut.chats.filter((c) => !held.includes(c))
    return held
  }

  /** puts back the frames of a chat turn whose message was sent */
  objReleaseTurns(held: ObjOutbox["chats"]): void {
    this.objOut.chats.push(...held)
  }

  /** the inbox messages and live events objectives made since the last call, for the server to wake and tell watchers */
  takeObjOutbox(): ObjOutbox {
    const out = this.objOut
    this.objOut = { deliveries: [], events: [], chats: [] }
    return out
  }

  /** Returns true while a retry is pending. Independent routes and dashboard streams can progress past failures in other streams. */
  flushObjOutbox(
    publish: { [K in keyof ObjOutbox]: (entry: ObjOutbox[K][number]) => void },
    order: "chats" | "events" | "independent",
    failed: (queue: keyof ObjOutbox, attempts: number, dropped: boolean, error: unknown, entry: ObjOutbox[keyof ObjOutbox][number]) => void,
  ): boolean {
    if (!this.objOut.deliveries.length && !this.objOut.chats.length && !this.objOut.events.length) return false
    const out = this.takeObjOutbox()
    const attempt = <K extends keyof ObjOutbox>(queue: K, entry: ObjOutbox[K][number]) => {
      let failure = this.objFailures.get(entry)
      if (order === "independent" && failure && this.now() - failure.countedAt < RelayCore.OBJ_RETRY_MS) return false
      try {
        publish[queue](entry)
      } catch (error) {
        const now = this.now()
        if (!failure || now - failure.countedAt >= RelayCore.OBJ_RETRY_MS) {
          failure = { attempts: (failure?.attempts ?? 0) + 1, countedAt: now }
        }
        const dropped = failure.attempts >= OBJ_FLUSH_ATTEMPTS
        try {
          failed(queue, failure.attempts, dropped, error, entry)
        } catch {}
        if (!dropped) {
          this.objFailures.set(entry, failure)
          return false
        }
      }
      this.objFailures.delete(entry)
      return true
    }

    const pending: ObjOutbox = { deliveries: [], events: [], chats: [] }
    const blocked = new Set<string>()
    const offered = new Set<string>()
    const offer = <K extends keyof ObjOutbox>(queue: K, entry: ObjOutbox[K][number], stream: string | null, seq?: unknown) => {
      // Reoffers of a pending frame must not start another retry budget.
      if (Number.isSafeInteger(seq)) {
        const key = `${stream}:${seq}`
        if (offered.has(key)) return
        offered.add(key)
      }
      if ((stream === null || !blocked.has(stream)) && attempt(queue, entry)) return
      if (stream !== null) blocked.add(stream)
      const kept: ObjOutbox[K][number][] = pending[queue]
      kept.push(entry)
    }
    if (order === "independent") {
      // A failed route must not take other recipients with it on drop.
      for (const d of out.deliveries) {
        for (const [i, endpoint] of d.endpoints.entries()) {
          const route = d.endpoints.length === 1 ? d : { ...d, endpoints: [endpoint], seqs: [d.seqs[i]!], addresses: [d.addresses[i]!] }
          offer("deliveries", route, `endpoint:${endpoint}`)
        }
      }
      const event = (e: ObjOutbox["events"][number]) => offer("events", e, `space:${e.space}`, e.seq)
      const chat = (c: ObjOutbox["chats"][number]) => {
        if ("message" in c) offer("chats", c, `chat:${c.message.chat}`, c.message.message.seq)
        else offer("chats", c, null)
      }
      // Retry both queues before new callbacks, preserving the order within each stream.
      const retries = <T extends object>(entries: T[]) => entries.splice(0, entries.findLastIndex((e) => this.objFailures.has(e)) + 1)
      retries(out.events).forEach(event)
      retries(out.chats).forEach(chat)
      out.events.forEach(event)
      out.chats.forEach(chat)
    } else {
      const drain = <K extends keyof ObjOutbox>(queue: K) => {
        for (const entry of out[queue]) offer(queue, entry, "all")
      }
      drain("deliveries")
      drain(order)
      drain(order === "chats" ? "events" : "chats")
    }
    if (!pending.deliveries.length && !pending.chats.length && !pending.events.length) return false
    this.objOut.deliveries = pending.deliveries.concat(this.objOut.deliveries)
    this.objOut.chats = pending.chats.concat(this.objOut.chats)
    this.objOut.events = pending.events.concat(this.objOut.events)
    return true
  }

  /**
   * a loud objectives event as one inbox message to each agent: kind `status`, `to` and `via` the item topic, from the actor's endpoint or the
   * human; each recipient passes the per-recipient checks, never the scope decision, and a refused one is skipped
   */
  private objDeliver(d: Parameters<ObjHost["deliver"]>[0]): boolean {
    const sender = this.byId(d.actor) ?? this.byId(this.humanId())!
    const now = this.now()
    const accepted: EndpointRow[] = []
    for (const id of d.to) {
      const row = this.byId(id)
      if (row?.kind !== "agent" || row.handle.startsWith(GONE_PREFIX) || row.id === sender.id) continue
      if (this.recipientRefusal(sender, row, "status", undefined, now)) continue
      accepted.push(row)
    }
    if (!accepted.length) return false
    const id = newId("msg", now)
    const expires = now + LIMITS.ttlDefaultS * 1000
    this.sql.all(
      `INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, link_parent, via, topic_seq, obj)
       VALUES (?, ?, NULL, 'status', ?, ?, ?, 'text/plain', 'public', '[]', 0, ?, ?, NULL, NULL, NULL, ?, NULL, ?)`,
      id,
      `obj:${d.obj.item}`,
      sender.id,
      d.via,
      d.text,
      now,
      expires,
      d.via,
      JSON.stringify(d.obj),
    )
    const seqs = accepted.map((row) => this.insertDelivery(id, row.id, expires))
    this.objOut.deliveries.push({
      id,
      seqs,
      from: this.address(sender),
      endpoints: accepted.map((r) => r.id),
      addresses: accepted.map((r) => this.address(r)),
      via: d.via,
    })
    return true
  }

  /** the open item a grant mapped this agent to, while it is still its agent */
  private objectiveView(row: EndpointRow, now?: number): Pick<EndpointView, "objective"> {
    if (!row.objective) return {}
    const objective = JSON.parse(row.objective) as NonNullable<EndpointView["objective"]>
    if (row.obj_spend) {
      const live = this.objConfirmed.get(row.obj_spend)
      if (!live || !this.objBridge?.connected() || live.until <= (now ?? this.now())) return {}
      return !row.handle.startsWith(GONE_PREFIX) && live.holder === this.mirrorHolder(row) ? { objective } : {}
    }
    if (row.obj_provider) {
      const current = this.objExternal?.binding?.()
      const saved = JSON.parse(row.obj_provider) as ProviderBinding & { holder: string }
      if (!current?.home || current.target !== saved.target || current.home !== saved.home || saved.holder !== this.mirrorHolder(row)) return {}
    }
    if (this.objExternal) return { objective }
    return this.objectives.objectiveOpen(objective.item, row.id) ? { objective } : {}
  }

  /** what objectives knows of an endpoint for wakes and side chats */
  protected objEndpoint(id: string): ObjEndpointState | null {
    const row = this.byId(id)
    if (row?.kind !== "agent") return null
    const now = this.now()
    const presence = this.presence(row, now)
    const wake = row.hibernate ? `hook:${row.hibernate}` : (wakeOf(row) ?? null)
    const offlineSince = Math.max(row.last_seen ?? row.created_at, row.hook_seen ?? 0)
    const revive = reviveRecord(row.wake_ref)
    return {
      presence,
      status: row.status_state ? { state: row.status_state, note: row.status_note ?? "" } : null,
      status_at: iso(row.last_seen),
      revivable: revivable(row),
      wake,
      waking: waking(row, now),
      declined: row.wake_declined,
      retired: row.handle.startsWith(GONE_PREFIX),
      stale: presence === "offline" && !wake && !revivable(row) && offlineSince < now - LIMITS.handleBoundS * 1000,
      title: row.title ?? null,
      machine: this.objMachineOf(row),
      harness: row.harness_session ? row.harness : (revive?.harness ?? row.harness),
      session: row.harness_session ?? revive?.session ?? null,
      transcript: row.harness_transcript,
      cwd: row.harness_session ? row.cwd : (revive?.cwd ?? row.cwd),
    }
  }

  /** Negotiated starts use the local id and only history belonging to the selected session. */
  objLocalSource(ref: string, mirrored = false): ({ id: string; revived?: boolean } & ObjEndpointState) | null {
    const row = this.byId(ref) ?? (mirrored ? undefined : this.byHandle(ref.slice(ref.lastIndexOf("/") + 1)))
    if (row?.kind !== "agent" || !this.localRow(row)) return null
    const state = this.objEndpoint(row.id)
    if (!state) return null
    if (!mirrored) return { id: row.id, ...state }
    if (state.retired || !state.harness || !validHarness(state.harness) || (state.session !== null && !HARNESS_SESSION.test(state.session))) return null
    const revived = !row.harness_session && state.session !== null
    const transcript = revived ? null : state.session ? transcriptPath(state.transcript, state.session) : state.transcript
    return { id: row.id, ...state, revived, transcript }
  }

  /** deletes a purged side chat's thread: its ordinary messages and their deliveries */
  objPurgeThread(thread: string): void {
    if (!thread.startsWith("chat:")) return
    this.sql.all(`DELETE FROM deliveries WHERE message_id IN (SELECT id FROM messages WHERE thread = ?)`, thread)
    this.sql.all(`DELETE FROM messages WHERE thread = ?`, thread)
  }

  /** the id of a side chat's endpoint on this machine, by its handle */
  objChatEndpoint(handle: string): string | null {
    return handle.startsWith("chat-") ? (this.byHandle(handle)?.id ?? null) : null
  }

  /** the machine an endpoint runs on: here this machine */
  protected objMachineOf(_row: EndpointRow): string | null {
    return this.hostMachine
  }

  /** an ask, a wake or a chat turn from objectives: one message, past the per-recipient checks, and for an agent sender its scope too */
  private objRequest(d: Parameters<ObjHost["request"]>[0]): { id: string } {
    const sender = (this.byId(d.actor)?.kind === "agent" ? this.byId(d.actor) : undefined) ?? this.byId(this.humanId())!
    const row = this.byId(d.to)
    if (row?.kind !== "agent" || row.handle.startsWith(GONE_PREFIX)) throw new RelayError("not_found", `no endpoint ${d.to}`)
    const now = this.now()
    if (sender.kind === "agent" && !this.mayMessage(sender, row))
      throw new RelayError("not_found", `${this.address(row)} is not reachable from ${this.address(sender)}`)
    const refusal = this.recipientRefusal(sender, row, d.kind, undefined, now)
    if (refusal) throw new RelayError(refusal.code, refusal.message, refusal.retry)
    const tree = sender.tree ?? sender.id
    if (sender.kind === "agent") this.treeGuard(sender, tree, 1, now, [this.address(row)], {})
    const id = newId("msg", now)
    const expires = now + LIMITS.ttlDefaultS * 1000
    this.sql.all(
      `INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, link_parent, via, topic_seq, obj)
       VALUES (?, ?, NULL, ?, ?, ?, ?, 'text/plain', 'public', '[]', 0, ?, ?, NULL, NULL, NULL, ?, NULL, ?)`,
      id,
      d.thread,
      d.kind,
      sender.id,
      d.via ?? this.address(row),
      d.text,
      now,
      expires,
      d.via,
      d.obj ? JSON.stringify(d.obj) : null,
    )
    const seq = this.insertDelivery(id, row.id, expires)
    this.sql.all(`INSERT INTO pair_events (from_ep, to_ep, at) VALUES (?, ?, ?)`, sender.id, row.id, now)
    if (sender.kind === "agent") this.sql.all(`INSERT INTO tree_events (tree, at) VALUES (?, ?)`, tree, now)
    this.objOut.deliveries.push({ id, seqs: [seq], from: this.address(sender), endpoints: [row.id], addresses: [this.address(row)], via: d.via })
    return { id }
  }

  objAskPending?: (tool: string, hook: string) => boolean

  /**
   * set by a host whose objectives an external provider serves: grant mapping and lane release go to it, after the change that caused them,
   * instead of to the local engine
   */
  objExternal: {
    binding?(): ProviderBinding | undefined
    drain?(): void
    busy?(tool: string, hook: string): boolean
    mapGrant(d: { granter: string; endpoint: string; objective: unknown; title: string; granter_item?: string }): void
    release(agent: string, parent: string | null): void
    answered(message: string, from: string, body: string): void
  } | null = null

  private objHostTable(): void {
    this.sql.all(
      `CREATE TABLE IF NOT EXISTS obj_host_jobs (id INTEGER PRIMARY KEY AUTOINCREMENT, kind TEXT NOT NULL, payload TEXT NOT NULL, attempts INTEGER NOT NULL, next_at INTEGER NOT NULL)`,
    )
    this.sql.all(`CREATE TABLE IF NOT EXISTS obj_host_state (key TEXT PRIMARY KEY, value TEXT NOT NULL)`)
    this.sql.all(`CREATE TABLE IF NOT EXISTS obj_host_seen (id TEXT PRIMARY KEY, at INTEGER NOT NULL)`)
  }

  /** a durable host call to the external provider */
  objJobAdd(kind: string, payload: unknown, delayMs: number | undefined = 30_000): number {
    this.objHostTable()
    return one<{ id: number }>(
      this.sql,
      `INSERT INTO obj_host_jobs (kind, payload, attempts, next_at) VALUES (?, ?, 0, ?) RETURNING id`,
      kind,
      JSON.stringify(payload),
      this.now() + delayMs,
    )!.id
  }

  private objSendTable(): void {
    this.sql.all(`CREATE TABLE IF NOT EXISTS obj_host_sends (caller TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, PRIMARY KEY (caller, key))`)
  }

  /** A v1 operation stays separate from the legacy copy and its generation counter. */
  objProviderSend(caller: string, key: string, value?: ProviderSend | null): ProviderSend | null {
    this.objSendTable()
    if (value === null) this.sql.all(`DELETE FROM obj_host_sends WHERE caller = ? AND key = ?`, caller, key)
    else if (value) {
      // A different target must retire pending forgets through the audited expiry path.
      if (value.state === "planned")
        this.tx(() => {
          const expired = this.sql.all<{ job: number | null }>(
            `DELETE FROM obj_host_sends WHERE json_extract(${HOST_SEND_JSON},'$.home') = ? AND json_extract(${HOST_SEND_JSON},'$.expires') <= ?
             AND NOT (json_extract(${HOST_SEND_JSON},'$.state') = 'forget' AND json_extract(${HOST_SEND_JSON},'$.job') IS NOT NULL
               AND json_extract(${HOST_SEND_JSON},'$.target') != ?)
             RETURNING json_extract(${HOST_SEND_JSON},'$.job') AS job`,
            value.home,
            value.expires - LIMITS.idempotencyS * 1000,
            value.target,
          )
          for (const { job } of expired) if (job !== null) this.objJobDone(job, false, 0)
        })
      this.sql.all(`INSERT OR REPLACE INTO obj_host_sends VALUES (?,?,?)`, caller, key, JSON.stringify(value))
    }
    const row = one<{ value: string }>(this.sql, `SELECT value FROM obj_host_sends WHERE caller = ? AND key = ?`, caller, key)
    return row ? (JSON.parse(row.value) as ProviderSend) : null
  }

  objQueueFinish(caller: string, key: string, send: ProviderSend, result: Record<string, unknown> | null): void {
    this.tx(() => {
      const job = this.objJobAdd("provider_idem_store", { target: send.target, home: send.home, caller, key, expected_op: send.op_id, result }, 0)
      this.objProviderSend(caller, key, result ? { ...send, state: "stored", result, job } : { ...send, state: "forget", job })
    })
  }

  objFinishDone(
    id: number,
    caller: string,
    key: string,
    op: string,
    ...[status, reason]: ["stored" | "forgotten" | "stale" | "refused"] | ["expired", "binding_changed" | "downgraded"]
  ): boolean {
    return this.tx(() => {
      const current = this.objProviderSend(caller, key)
      const matches = current?.op_id === op && current.job === id
      if (status === "expired") {
        if (!matches || current.state !== "forget" || current.expires > this.now()) return false
        const job = one(
          this.sql,
          `DELETE FROM obj_host_jobs WHERE id = ? AND kind = 'provider_idem_store'
           AND json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.expected_op') = ?
           AND json_type(CASE WHEN json_valid(payload) THEN payload END,'$.result') = 'null' RETURNING id`,
          id,
          op,
        )
        if (!job) return false
        this.audit("provider_forget_expired", null, null, { home: current.home, op_id: op, key, reason })
      } else this.objJobDone(id, false, 0)
      if (!matches) return false
      if (status === "stored" || status === "refused") {
        delete current.job
        this.objProviderSend(caller, key, current)
      } else this.objProviderSend(caller, key, null)
      return true
    })
  }

  /** drops the queued host calls of `kind` for one caller's `client_id` key, which a newer call for that key replaces */
  objJobDrop(kind: string, caller: string, key: string): void {
    this.objHostTable()
    this.sql.all(
      `DELETE FROM obj_host_jobs WHERE kind = ?
       AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.caller') = ?
       AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.key') = ?`,
      kind,
      caller,
      key,
    )
  }

  private objQueueAsk(comment: string, message: string, to: string | undefined): void {
    this.objJobAdd("obj_ask_sent", { comment, message, to }, 0)
    this.objDropAskErrors(comment)
  }

  /** An already delivered request may have a registration in backoff or a saved hold without a target. */
  objQueueDeliveredAsk(comment: string, message: string, to: string | undefined): boolean {
    return this.tx(() => {
      if (this.objAskRegistering(message)) {
        this.objDropAskErrors(comment)
        return false
      }
      this.objQueueAsk(comment, message, to)
      return true
    })
  }

  /** A delivered request supersedes earlier error reports for its ask. */
  objDropAskErrors(comment: string): void {
    this.objHostTable()
    this.sql.all(
      `DELETE FROM obj_host_jobs WHERE kind = 'obj_ask_sent'
       AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.comment') = ?
       AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.error') IS NOT NULL`,
      comment,
    )
  }

  /** An answer waits for its registration even during backoff. */
  objAskRegistering(message: string): boolean {
    this.objHostTable()
    return !!one(
      this.sql,
      `SELECT 1 FROM obj_host_jobs WHERE kind = 'obj_ask_sent' AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.message') = ?`,
      message,
    )
  }

  /** whether a queued host call is still queued, not dropped by a newer one */
  objJobLive(id: number): boolean {
    return !!one(this.sql, `SELECT 1 FROM obj_host_jobs WHERE id = ?`, id)
  }

  /** the due host calls, oldest first, answers after the rest so the registrations they wait for always run first */
  objJobsDue(limit = 50): { id: number; kind: string; payload: unknown; attempts: number }[] {
    this.objHostTable()
    this.objSendTable()
    const now = this.now()
    // A known binding change makes the forget deadline take precedence over retry backoff.
    const binding = this.objExternal?.binding?.()
    const legacy = this.objExternal?.binding && !binding
    const job = "CASE WHEN json_valid(j.payload) THEN j.payload END"
    const earlier = "CASE WHEN json_valid(e.payload) THEN e.payload END"
    return this.sql
      .all<{ id: number; kind: string; payload: string; attempts: number }>(
        `SELECT id, kind, payload, attempts FROM obj_host_jobs j
         WHERE (next_at <= ? OR (kind = 'provider_grant_map' AND json_extract(${job},'$.mapping') IS NULL AND json_extract(${job},'$.expires') <= ?)
           OR (kind = 'provider_idem_store' AND json_type(${job},'$.result') = 'null'
             AND (? OR json_extract(${job},'$.target') != ? OR json_extract(${job},'$.home') != ?)
             AND EXISTS (SELECT 1 FROM obj_host_sends WHERE caller = json_extract(${job},'$.caller') AND key = json_extract(${job},'$.key')
               AND json_extract(${HOST_SEND_JSON},'$.job') = j.id AND json_extract(${HOST_SEND_JSON},'$.expires') <= ?)))
         AND (kind != 'provider_grant_map' OR NOT EXISTS (
           SELECT 1 FROM obj_host_jobs e WHERE e.kind = j.kind AND e.id < j.id
             AND json_extract(${earlier},'$.target') = json_extract(${job},'$.target')
             AND json_extract(${earlier},'$.endpoint') = json_extract(${job},'$.endpoint')))
         ORDER BY CASE WHEN kind = 'obj_answered' THEN 1 ELSE 0 END, id LIMIT ?`,
        now,
        now,
        legacy ? 1 : 0,
        binding?.home ? binding.target : null,
        binding?.home ?? null,
        now,
        limit,
      )
      .flatMap((r) => {
        try {
          return [{ ...r, payload: JSON.parse(r.payload) as unknown }]
        } catch (error) {
          if (!(error instanceof SyntaxError)) throw error
          this.objJobDone(r.id, false, r.attempts)
          return []
        }
      })
  }

  objJobDone(id: number, retry: boolean, attempts: number, baseMs = 30_000): void {
    if (!retry) this.sql.all(`DELETE FROM obj_host_jobs WHERE id = ?`, id)
    else
      this.sql.all(
        `UPDATE obj_host_jobs SET attempts = ?, next_at = ? WHERE id = ?`,
        attempts + 1,
        this.now() + Math.min(3_600_000, baseMs * 2 ** Math.min(attempts, 20)),
        id,
      )
  }

  /** a durable value for the external provider: its event cursor */
  objState(key: string, value?: string): string | null {
    this.objHostTable()
    if (value !== undefined) this.sql.all(`INSERT OR REPLACE INTO obj_host_state (key, value) VALUES (?, ?)`, key, value)
    return one<{ value: string }>(this.sql, `SELECT value FROM obj_host_state WHERE key = ?`, key)?.value ?? null
  }

  /**
   * the host's own copy of what a caller's `client_id` answers at an external provider, so a retry never sees the provider's result from before
   * the send; `forgotten` marks a key whose turn could not be sent. Kept for a day
   */
  objIdemLocal(
    caller: string,
    key: string,
    value?: { result: unknown; boot?: string; prior?: unknown } | "forgotten" | null,
  ): { result: unknown; boot?: string; prior?: unknown } | "forgotten" | null {
    this.sql.all(
      `CREATE TABLE IF NOT EXISTS obj_host_idem (caller TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (caller, key))`,
    )
    if (value === null) this.sql.all(`DELETE FROM obj_host_idem WHERE caller = ? AND key = ?`, caller, key)
    else if (value !== undefined) {
      this.sql.all(`DELETE FROM obj_host_idem WHERE at < ?`, this.now() - LIMITS.idempotencyS * 1000)
      this.sql.all(`INSERT OR REPLACE INTO obj_host_idem (caller, key, value, at) VALUES (?, ?, ?, ?)`, caller, key, JSON.stringify(value), this.now())
    }
    const row = one<{ value: string; at: number }>(this.sql, `SELECT value, at FROM obj_host_idem WHERE caller = ? AND key = ?`, caller, key)
    return row && row.at >= this.now() - LIMITS.idempotencyS * 1000
      ? (JSON.parse(row.value) as { result: unknown; boot?: string; prior?: unknown } | "forgotten")
      : null
  }

  /** the generation of a caller's `client_id` at the host, kept beside its copy for the same day; `next` starts a new one */
  objIdemGen(caller: string, key: string, next = false): string {
    this.sql.all(
      `CREATE TABLE IF NOT EXISTS obj_host_idem (caller TEXT NOT NULL, key TEXT NOT NULL, value TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (caller, key))`,
    )
    const owner = `gen:${caller}`
    if (next) {
      this.sql.all(`DELETE FROM obj_host_idem WHERE at < ?`, this.now() - LIMITS.idempotencyS * 1000)
      this.sql.all(`INSERT OR REPLACE INTO obj_host_idem (caller, key, value, at) VALUES (?, ?, ?, ?)`, owner, key, crypto.randomUUID(), this.now())
    }
    return one<{ value: string }>(this.sql, `SELECT value FROM obj_host_idem WHERE caller = ? AND key = ?`, owner, key)?.value ?? ""
  }

  /** whether a provider frame was handled already; marks it handled */
  objSeen(id: string): boolean {
    this.objHostTable()
    if (one(this.sql, `SELECT 1 FROM obj_host_seen WHERE id = ?`, id)) return true
    this.sql.all(`INSERT INTO obj_host_seen (id, at) VALUES (?, ?)`, id, this.now())
    this.sql.all(`DELETE FROM obj_host_seen WHERE at < ?`, this.now() - LIMITS.idempotencyS * 7000)
    return false
  }

  /** drops endpoints' objective once an external provider reports the item closed (any endpoint) or handed away from `endpoint` */
  objClearObjective(item: string, endpoint: string | null): void {
    for (const row of this.sql.all<{ id: string; objective: string }>(
      `SELECT id, objective FROM endpoints WHERE objective IS NOT NULL AND obj_spend IS NULL`,
    )) {
      if (endpoint !== null && row.id !== endpoint) continue
      if ((JSON.parse(row.objective) as { item: string }).item === item) this.sql.all(`UPDATE endpoints SET objective = NULL WHERE id = ?`, row.id)
    }
  }

  private holdsObjective(row: EndpointRow): boolean {
    if (this.objExternal) return row.objective !== null
    return !!one(this.sql, `SELECT 1 FROM obj_items WHERE agent = ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL LIMIT 1`, row.id)
  }

  /** hands a retired agent's items to its spawn parent, in the local engine or through the external provider */
  private objRelease(agent: string): void {
    if (!this.objExternal) {
      this.objectives.release(agent, "parent", true)
      return
    }
    const row = this.byId(agent)
    this.objExternal.release(agent, row ? (this.ancestorsOf(row)[0] ?? null) : null)
  }

  /**
   * the principals an external provider needs to enforce section 21.6 (Appendix I, principals): this host's endpoints with their spawn parent,
   * tree, groups and the trees and groups they administer, presence and wake state
   */
  /**
   * changes when the principal records may have: an endpoint came, went, moved or was renamed, its harness session moved, or a group membership
   * or an admin grant changed
   */
  objPrincipalStamp(): string {
    const row = one<{ n: number; at: number | null; g: number; a: number; ids: string | null }>(
      this.sql,
      `SELECT (SELECT COUNT(*) FROM endpoints) AS n, (SELECT MAX(created_at) FROM endpoints) AS at,
              (SELECT COUNT(*) FROM group_members) AS g, (SELECT COUNT(*) FROM admins WHERE revoked_at IS NULL) AS a,
              (SELECT group_concat(name || '=' || COALESCE(id, ''), ',') FROM groups) AS ids`,
    )
    const shape = this.sql
      .all<{ id: string; handle: string; parent_ep: string | null; tree: string | null; session: string | null }>(
        `SELECT id, handle, parent_ep, tree, json_array(harness, harness_session, harness_transcript, cwd, wake_ref) AS session
         FROM endpoints WHERE kind IN ('agent', 'human') ORDER BY id`,
      )
      .map((r) => `${r.id}/${r.handle}/${r.parent_ep ?? ""}/${r.tree ?? ""}/${r.session ?? ""}`)
      .concat(
        this.sql
          .all<{ subject: string; scope_kind: string; scope: string; scope_id: string | null }>(
            `SELECT subject, scope_kind, scope, scope_id FROM admins WHERE revoked_at IS NULL ORDER BY subject, scope_kind, scope, scope_id`,
          )
          .map((a) => `admin:${a.subject}/${a.scope_kind}/${a.scope}/${a.scope_id ?? ""}`),
        this.sql
          .all<{ name: string; endpoint: string }>(`SELECT name, endpoint FROM group_members ORDER BY name, endpoint`)
          .map((g) => `group:${g.name}/${g.endpoint}`),
      )
      .join(",")
    return `${row?.n}:${row?.at}:${row?.g}:${row?.a}:${row?.ids}:${this.hash(shape)}`
  }

  objPrincipalRecords(limit = 5000): Record<string, unknown>[] {
    const rows = this.sql.all<EndpointRow>(
      `SELECT * FROM endpoints WHERE kind IN ('agent', 'human') AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}' ORDER BY id LIMIT ?`,
      limit,
    )
    const now = this.now()
    return rows.map((row) => {
      const admin = this.adminRows(row.id).filter((a) => a.scope_kind === "tree" || this.grantedOn(a))
      const view = this.objPrincipal(row.id)
      const state = row.kind === "agent" ? this.objEndpoint(row.id) : null
      return {
        id: row.id,
        kind: row.kind,
        address: view?.address ?? null,
        name: view?.name ?? row.handle,
        parent: row.parent_ep,
        tree: row.tree ?? row.id,
        groups: this.sql.all<{ name: string }>(`SELECT name FROM group_members WHERE endpoint = ?`, row.id).map((g) => g.name),
        admin_trees: admin.filter((a) => a.scope_kind === "tree").map((a) => a.scope),
        admin_groups: admin.filter((a) => a.scope_kind !== "tree").map((a) => a.scope),
        steward: row.kind === "human",
        ...(state ? { endpoint: state } : { presence: this.presence(row, now) }),
      }
    })
  }

  /** delivers a message an external objectives provider asked for, past the per-recipient checks; a refused one is dropped */
  objProviderMessage(m: {
    id?: string
    from: string | null
    to: string
    kind: "request" | "message" | "status"
    text: string
    thread: string
    via: string | null
    obj: unknown
  }): boolean {
    const row = this.byId(m.to) ?? this.lookup(m.to)
    if (!row) return false
    return this.tx(() => {
      if (typeof m.id === "string" && this.objSeen(`frame:${m.id}`)) return false
      return this.objProviderDeliver(row, m)
    })
  }

  private objProviderDeliver(row: EndpointRow, m: Parameters<RelayCore["objProviderMessage"]>[0]): boolean {
    if (m.kind === "status" && m.obj && m.via) {
      this.objDeliver({ actor: m.from ?? this.humanId(), to: [row.id], text: String(m.text).slice(0, LIMITS.bodyBytes), via: m.via, obj: m.obj as never })
      return true
    }
    try {
      this.objRequest({
        actor: m.from ?? this.humanId(),
        to: row.id,
        kind: m.kind === "status" ? "message" : m.kind,
        text: String(m.text).slice(0, LIMITS.bodyBytes),
        thread: String(m.thread).slice(0, 64),
        via: m.via,
        obj: (m.obj as Parameters<ObjHost["request"]>[0]["obj"]) ?? null,
        strict: false,
      })
      return true
    } catch (error) {
      if (error instanceof RelayError) return false
      throw error
    }
  }

  /** the caller an external objectives provider is given for an actor: its principal, kind and name, never a credential */
  objProviderCaller(actor: ScopeActor | null): { principal: string; kind: "agent" | "human" | "member"; name: string; steward: boolean; read_only: boolean } {
    const caller = this.objCaller(actor)
    return {
      principal: caller.principal,
      kind: caller.kind,
      name: this.objPrincipal(caller.principal)?.name ?? caller.principal,
      steward: caller.steward,
      read_only: caller.readOnly === true,
    }
  }

  /** The holder is stable across handle and scope epoch changes. */
  protected mirrorHolder(row: EndpointRow): string | null {
    return row.kind === "agent" ? this.hash(row.spawned_at ? `${row.id}@${row.spawned_at}` : row.id).slice(0, 24) : null
  }

  objRefHome?: (item: string) => "local" | "org" | null
  objBridge?: { target: string | null; redact: boolean; connected(): boolean; drain(): void }
  private readonly objConfirmed = new Map<string, { holder: string; until: number }>()

  /** A reconnect must confirm every saved view again, even if its next check was not due yet. */
  objGrantReconnect(): void {
    this.objConfirmed.clear()
    this.sql.all(`UPDATE obj_bridge_grants SET next_at = 0`)
  }

  /** Only the first outstanding spend per worker may run, even when it is backing off. */
  objGrantDue(): BridgeGrant[] {
    return this.sql
      .all<Omit<BridgeGrant, "spend" | "answer"> & { spend: string | null; answer: string | null }>(
        `SELECT op_id, worker, holder, target, attempts, expires_at, spend, answer FROM obj_bridge_grants AS j
       WHERE next_at <= ? AND NOT EXISTS (SELECT 1 FROM obj_bridge_grants AS earlier WHERE earlier.worker = j.worker AND earlier.id < j.id)
       ORDER BY next_at, id LIMIT 50`,
        this.now(),
      )
      .map((r) => ({ ...r, spend: json<BridgeSpend | null>(r.spend, null), answer: json<BridgeGrant["answer"]>(r.answer, null) }))
  }

  objGrantActive(job: BridgeGrant): boolean {
    const held = (id: string, holder: string | null) => {
      const row = this.byId(id)
      return row && this.localRow(row) && !row.handle.startsWith(GONE_PREFIX) && this.mirrorHolder(row) === holder
    }
    if (this.objBridge?.target !== job.target || !held(job.worker, job.holder)) return false
    return job.spend ? this.now() < job.expires_at && !!held(job.spend.granter, job.spend.from_holder ?? null) : this.byId(job.worker)?.obj_spend === job.op_id
  }

  objGrantMirrors(job: BridgeGrant): string[] {
    const ids = job.spend ? [job.spend.granter, job.worker] : [job.worker]
    return [...new Set(ids.flatMap((id) => [...this.ancestorsOf(this.mustEndpoint(id))].reverse().concat(id)))]
  }

  /** Replace the spend with only the answer and validation data before the first read. */
  objGrantAnswered(job: BridgeGrant, answer: NonNullable<BridgeGrant["answer"]>): void {
    if (this.byId(job.worker)?.obj_spend !== job.op_id) this.objGrantDrop(job)
    else this.sql.all(`UPDATE obj_bridge_grants SET spend = NULL, answer = ?, attempts = 0, next_at = 0 WHERE op_id = ?`, JSON.stringify(answer), job.op_id)
  }

  objGrantDrop(job: Pick<BridgeGrant, "worker" | "op_id">): void {
    this.objConfirmed.delete(job.op_id)
    this.tx(() => {
      this.sql.all(`DELETE FROM obj_bridge_grants WHERE op_id = ?`, job.op_id)
      this.sql.all(`UPDATE endpoints SET objective = NULL, obj_spend = NULL WHERE id = ? AND obj_spend = ?`, job.worker, job.op_id)
    })
  }

  objGrantRetry(job: BridgeGrant, baseMs: number, retryAfterS = 0): void {
    this.objConfirmed.delete(job.op_id)
    const next = this.now() + Math.max(retryAfterS * 1000, Math.min(60_000, baseMs * 2 ** Math.min(job.attempts, 20)))
    this.sql.all(
      `UPDATE obj_bridge_grants SET attempts = attempts + 1, next_at = ? WHERE op_id = ?`,
      job.spend ? Math.min(next, job.expires_at) : next,
      job.op_id,
    )
  }

  objGrantConfirmed(job: BridgeGrant): void {
    const now = this.now()
    this.tx(() => {
      this.sql.all(`UPDATE endpoints SET objective = ? WHERE id = ? AND obj_spend = ?`, JSON.stringify(job.answer!.mapping), job.worker, job.op_id)
      this.sql.all(`UPDATE obj_bridge_grants SET attempts = 0, next_at = ? WHERE op_id = ?`, now + 45_000, job.op_id)
    })
    this.objConfirmed.set(job.op_id, { holder: job.holder, until: now + 60_000 })
  }

  objProviderGrantLive(job: ProviderGrant): boolean {
    const held = (id: string, holder: string | null) => {
      const row = this.byId(id)
      return row && this.localRow(row) && !row.handle.startsWith(GONE_PREFIX) && this.mirrorHolder(row) === holder
    }
    return !!held(job.endpoint, job.holder) && (job.mapping ? this.objProviderCurrent(job) : this.now() < job.expires && !!held(job.spend.granter, job.from))
  }

  private objProviderCurrent(job: ProviderGrant): boolean {
    const current = this.byId(job.endpoint)?.obj_provider
    return !!current && JSON.parse(current).op_id === job.op_id
  }

  /** Pin a pending binding, or save the remote answer before checking the worker's assignment. */
  objProviderGrantSave(id: number, job: ProviderGrant): void {
    this.sql.all(`UPDATE obj_host_jobs SET payload = ? WHERE id = ?`, JSON.stringify(job), id)
  }

  /** Finish the job and report whether it installed its mapping. */
  objProviderGrantDone(id: number, job: ProviderGrant, confirmed = false): boolean {
    return this.tx(() => {
      this.objJobDone(id, false, 0)
      if (!this.objProviderCurrent(job)) return false
      const { target, home, holder, op_id } = job
      const installed = confirmed && !!job.mapping && this.objProviderGrantLive(job)
      if (installed)
        this.sql.all(
          `UPDATE endpoints SET objective = ?, obj_provider = ? WHERE id = ?`,
          JSON.stringify(job.mapping),
          JSON.stringify({ target, home, holder, op_id }),
          job.endpoint,
        )
      else this.sql.all(`UPDATE endpoints SET obj_provider = NULL WHERE id = ?`, job.endpoint)
      return installed
    })
  }

  /** an endpoint's objective as an external provider mapped it */
  objSetObjective(endpoint: string, objective: { item: string; short_id: string; address: string } | null): boolean {
    return !!one(
      this.sql,
      `UPDATE endpoints SET objective = ? WHERE id = ? AND obj_spend IS NULL AND obj_provider IS NULL RETURNING id`,
      objective ? JSON.stringify(objective) : null,
      endpoint,
    )
  }

  /** maps a spent spawn grant's objective onto the endpoint that spent it; never refuses the claim */
  private objMapGrant(grant: GrantRow, endpoint: string): void {
    if (!grant.objective) return
    let spec: { item?: string; kind?: "issue" | "project"; brief?: string } | false
    try {
      spec = JSON.parse(grant.objective) as typeof spec
    } catch {
      return
    }
    if (spec === false) return
    const objective = spec
    try {
      const granter = this.byId(grant.issuer)
      const row = this.byId(endpoint)
      if (!granter || !row) return
      const granterItem = granter.objective ? (JSON.parse(granter.objective) as { item: string }).item : null
      const org = objective.item ? this.objRefHome?.(objective.item) === "org" : !!granter.obj_spend
      if (org) {
        const bridge = this.objBridge
        const holder = this.mirrorHolder(row)
        const from = this.mirrorHolder(granter)
        if (!holder || !bridge?.target || grant.obj_bridge !== JSON.stringify([bridge.target, from])) return
        const target = bridge.target
        if (
          !objective.item &&
          (!granterItem || !one(this.sql, `SELECT 1 FROM obj_bridge_grants WHERE op_id = ? AND target = ? AND holder = ?`, granter.obj_spend!, target, from))
        )
          return
        const now = this.now()
        const opId = grantSpendId(now)
        const spend: BridgeSpend = {
          granter: grant.issuer,
          ...(from ? { from_holder: from } : {}),
          objective,
          title: bridge.redact ? row.handle : (row.title ?? grant.title ?? row.handle),
          ...(!objective.item && granterItem ? { granter_item: granterItem } : {}),
        }
        this.tx(() => {
          this.sql.all(
            `INSERT INTO obj_bridge_grants (op_id, worker, holder, target, spend, next_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?)`,
            opId,
            endpoint,
            holder,
            target,
            JSON.stringify(spend),
            now,
            now + LIMITS.idempotencyS * 1000,
          )
          this.sql.all(`UPDATE endpoints SET objective = NULL, obj_provider = NULL, obj_spend = ? WHERE id = ?`, opId, endpoint)
          this.sql.all(`UPDATE obj_bridge_grants SET next_at = 0 WHERE worker = ? AND spend IS NULL`, endpoint)
        })
        queueMicrotask(() => bridge.drain())
        return
      }
      if (this.objExternal) {
        const legacy = { title: row.title ?? row.handle, ...(granterItem && !granter.obj_spend ? { granter_item: granterItem } : {}) }
        const issued = grant.obj_provider ? (JSON.parse(grant.obj_provider) as ProviderBinding & { holder: string | null }) : null
        const binding = this.objExternal.binding?.() ?? (issued?.home ? { target: issued.target, home: issued.home } : undefined)
        if (issued && binding) {
          const holder = this.mirrorHolder(row)
          if (
            !holder ||
            issued.holder !== this.mirrorHolder(granter) ||
            (issued.target && issued.target !== binding.target) ||
            (issued.home && binding.home && issued.home !== binding.home)
          )
            return
          let home = issued.home ?? binding.home
          if (!objective.item) {
            if (!granterItem) return
            if (granter.obj_provider) {
              const parent = JSON.parse(granter.obj_provider) as ProviderBinding & { holder: string }
              if (parent.holder !== issued.holder || parent.target !== binding.target || (home && parent.home !== home)) return
              home = parent.home
            }
          }
          const now = this.now()
          const op_id = grantSpendId(now)
          const job: ProviderGrant = {
            ...binding,
            home,
            op_id,
            endpoint,
            holder,
            from: issued.holder,
            expires: now + LIMITS.idempotencyS * 1000,
            ...(!home ? { legacy } : {}),
            spend: {
              granter: grant.issuer,
              objective,
              title: row.title ?? grant.title ?? row.handle,
              ...(!objective.item && granterItem ? { granter_item: granterItem } : {}),
            },
          }
          this.tx(() => {
            this.objJobAdd("provider_grant_map", job, 0)
            this.sql.all(
              `UPDATE obj_host_jobs SET next_at = 0 WHERE kind = 'provider_grant_map'
              AND json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.endpoint') = ?
              AND json_extract(CASE WHEN json_valid(payload) THEN payload END,'$.mapping') IS NOT NULL`,
              endpoint,
            )
            this.sql.all(`UPDATE endpoints SET objective = NULL, obj_spend = NULL, obj_provider = ? WHERE id = ?`, JSON.stringify({ op_id }), endpoint)
          })
          const drain = this.objExternal.drain
          if (drain) queueMicrotask(drain)
          return
        }
        if (row.obj_spend || row.obj_provider)
          this.sql.all(`UPDATE endpoints SET objective = NULL, obj_spend = NULL, obj_provider = NULL WHERE id = ?`, endpoint)
        this.objExternal.mapGrant({ granter: grant.issuer, endpoint, objective, ...legacy })
        return
      }
      this.tx(() => {
        const mapped = this.objectives.mapObjective(
          granter.kind === "agent" ? { principal: granter.id, kind: "agent", steward: false } : { principal: this.humanId(), kind: "human", steward: true },
          endpoint,
          objective,
          row.title ?? row.handle,
          granterItem,
        )
        if (mapped) this.sql.all(`UPDATE endpoints SET objective = ?, obj_spend = NULL, obj_provider = NULL WHERE id = ?`, JSON.stringify(mapped), endpoint)
      })
    } catch {}
  }

  /** the objective a grant carries: `{item?, kind?, brief?}` or `false`, checked and stored as JSON */
  protected objectiveParam(value: unknown): string | null {
    if (value === undefined || value === null) return null
    if (value === false) return "false"
    if (typeof value !== "object" || Array.isArray(value)) throw new RelayError("invalid_params", "objective is {item?, kind?, brief?} or false")
    const o = value as Record<string, unknown>
    for (const k of Object.keys(o)) if (!["item", "kind", "brief"].includes(k)) throw new RelayError("invalid_params", `objective takes no ${k}`)
    if (o.item !== undefined && (typeof o.item !== "string" || !o.item.trim() || o.item.length > 512))
      throw new RelayError("invalid_params", "objective.item is an item")
    if (o.kind !== undefined && o.kind !== "issue" && o.kind !== "project") throw new RelayError("invalid_params", "objective.kind is issue or project")
    if (o.brief !== undefined && (typeof o.brief !== "string" || utf8Bytes(o.brief) > 65_536))
      throw new RelayError("invalid_params", "objective.brief is text of at most 65536 bytes")
    if (o.item === undefined && o.kind === undefined) throw new RelayError("invalid_params", "objective names an item, a kind or both")
    if (typeof o.brief === "string" && findSecret(o.brief)) throw new RelayError("secret_refused", "the brief looks like it carries a credential")
    return JSON.stringify({
      ...(o.item ? { item: (o.item as string).trim() } : {}),
      ...(o.kind ? { kind: o.kind } : {}),
      ...(o.brief ? { brief: o.brief } : {}),
    })
  }

  /** `recipient` names the delivery's endpoint when there is no `seq`: a send to several addresses shows each recipient only itself */
  protected envelope(row: MessageRow, seq?: number, recipient?: string): Envelope {
    const sender = this.byId(row.from_ep)
    const delivery = seq === undefined ? undefined : one<{ endpoint: string }>(this.sql, `SELECT endpoint FROM deliveries WHERE seq = ?`, seq)
    const to = delivery ? this.byId(delivery.endpoint) : undefined
    const own = to ?? (recipient === undefined ? undefined : this.byId(recipient))
    const seen = sender && to ? relation(this.subject(sender), this.subject(to)) : undefined
    const rel = seen === "human" && row.sender_tty === 0 ? "human, no terminal" : seen
    const kin = this.kinship(sender, to, row.created_at)
    const decision = storedDecision(row.decision)
    return {
      ...(seq !== undefined ? { seq } : {}),
      id: row.id,
      thread: row.thread,
      reply_to: row.reply_to,
      kind: row.kind,
      from: {
        address: sender ? this.address(sender) : row.from_ep,
        endpoint: row.from_ep,
        user: this.user,
        auth: "local-uid",
        claims: {
          harness: sender?.harness ?? null,
          model: sender?.model ?? null,
          ...(row.sender_tty === null || row.sender_tty === undefined ? {} : { tty: row.sender_tty === 1 }),
        },
        ...(rel ? { rel } : {}),
      },
      to: own && row.to_addr.includes(",") ? this.address(own) : row.to_addr,
      body: { text: row.body, mime: row.mime },
      data_class: row.data_class,
      attachments: JSON.parse(row.attachments) as Envelope["attachments"],
      hop: row.hop,
      created_at: iso(row.created_at)!,
      expires_at: iso(row.expires_at)!,
      ...(row.require_reply === 1 ? { require_reply: true as const } : {}),
      ...(row.link_parent ? { link: { parent: row.link_parent } } : {}),
      ...(row.via ? { via: row.via } : kin),
      ...(row.obj ? { obj: JSON.parse(row.obj) as NonNullable<Envelope["obj"]> } : {}),
      ...(decision ? { decision } : {}),
      ...(row.choice ? { choice: row.choice } : {}),
    }
  }

  /** {@link kinOf} with the steer key: a parent without the key, to a recipient whose spawn grant has one, is only an `ancestor` */
  private kinship(sender: EndpointRow | undefined, recipient: EndpointRow | undefined, sentAt: number): Pick<Envelope, "relation" | "parent_key"> {
    const kin = this.kinOf(sender, recipient, sentAt)
    if (kin !== "parent") return kin ? { relation: kin } : {}
    const key = this.parentKey(sender!, recipient!, sentAt)
    return key.parent_key || !this.steerIssuers(recipient!).length ? { relation: "parent", ...key } : { relation: "ancestor" }
  }

  /** the issuers of the unrevoked `swarm spawn` grants with a steer key that `recipient` spent */
  private steerIssuers(recipient: EndpointRow): string[] {
    return this.sql
      .all<{ issuer: string }>(`SELECT DISTINCT issuer FROM grants WHERE used_by = ? AND spawn = 1 AND revoked_at IS NULL AND steer IS NOT NULL`, recipient.id)
      .map((row) => row.issuer)
  }

  /** the steer key of the unrevoked `swarm spawn` grant `sender` issued and `recipient` spent before a message `sender` sent at `sentAt` */
  private parentKey(sender: EndpointRow, recipient: EndpointRow, sentAt: number): { parent_key?: string } {
    const grant = one<{ steer: string }>(
      this.sql,
      `SELECT steer FROM grants WHERE issuer = ? AND used_by = ? AND spawn = 1 AND revoked_at IS NULL AND steer IS NOT NULL AND created_at <= ? ORDER BY created_at DESC LIMIT 1`,
      sender.id,
      recipient.id,
      sentAt,
    )
    return grant ? { parent_key: grant.steer } : {}
  }

  /**
   * how a local agent recipient stands to a local agent sender, from the broker's own rows: `parent` when the sender issued a grant the
   * recipient's current incarnation spent (a new incarnation revokes the grants an earlier holder spent) or is its ancestor, `child` when it
   * is the recipient's descendant. A human, the relay, another machine's row and a message from before the sender's row was taken over get none
   */
  private kinOf(sender: EndpointRow | undefined, recipient: EndpointRow | undefined, sentAt: number): Envelope["relation"] {
    if (!sender || !recipient || sender.id === recipient.id || sender.kind !== "agent" || recipient.kind !== "agent") return undefined
    if (!this.localRow(sender) || !this.localRow(recipient) || sender.handle.startsWith(GONE_PREFIX) || (sender.reset_at ?? 0) > sentAt) return undefined
    if (this.ancestorsOf(recipient).includes(sender.id)) return "parent"
    if (one(this.sql, `SELECT 1 FROM grants WHERE issuer = ? AND used_by = ? AND revoked_at IS NULL LIMIT 1`, sender.id, recipient.id)) return "parent"
    return this.ancestorsOf(sender).includes(recipient.id) ? "child" : undefined
  }

  // judging

  /** the sender and one recipient as a judge boundary reads them */
  judgePair(from: string, to: string): { sender: PolicySubject & { address: string }; recipient: PolicySubject & { address: string } } {
    const named = (row: EndpointRow) => ({ ...this.subject(row), address: this.address(row) })
    return { sender: named(this.mustEndpoint(from)), recipient: named(this.mustEndpoint(to)) }
  }

  /** the sender, its lineage tree root and the recipients of a send, resolved and scope-checked exactly as send does, so a judge never sees or holds for an endpoint the sender cannot reach */
  judgeSubjects(
    from: string,
    params: Pick<SendParams, "to" | "reply_to" | "kind">,
    origin: { tty?: boolean; unverified?: boolean } = {},
  ): { sender: PolicySubject & { address: string }; recipients: (PolicySubject & { address: string })[]; tree: string } {
    const sender = this.mustEndpoint(from)
    const unverified = sender.kind === "human" && origin.unverified === true
    const named = (row: EndpointRow) => ({ ...this.subject(row), address: this.address(row) })
    if (isTopicAddress(params.to))
      return { sender: named(sender), recipients: this.topicReach(sender, params.to, unverified).map(named), tree: sender.tree ?? sender.id }
    const targets = Array.isArray(params.to) ? params.to : [params.to]
    if (targets.length < 1 || targets.length > LIMITS.recipients) throw new RelayError("invalid_params", `to takes 1 to ${LIMITS.recipients} addresses`)
    const parent = params.reply_to === undefined ? undefined : this.replyParent(from, params.reply_to, params.kind === "reply")
    const replyTo = params.kind === "reply" ? parent : undefined
    const resolved: EndpointRow[] = []
    const pending: (PolicySubject & { address: string })[] = []
    for (const address of targets) {
      const text = typeof address === "string" ? address.trim() : address
      if (typeof text === "string" && (text.startsWith("group:") || text === "tree:children")) {
        resolved.push(...this.expand(sender, text, replyTo))
        continue
      }
      const spawned = this.unjoinedTarget(sender, address, this.now())
      if (spawned) {
        pending.push({
          handle: spawned.name!,
          harness: null,
          kind: "agent",
          labels: json<Record<string, string>>(spawned.labels, {}),
          address: `${this.user}/${spawned.name}`,
        })
        continue
      }
      resolved.push(this.sendTarget(sender, address, replyTo, unverified))
    }
    return {
      sender: named(sender),
      recipients: [...[...new Map(resolved.map((row) => [row.id, row])).values()].map(named), ...pending],
      tree: sender.tree ?? sender.id,
    }
  }

  /** a judge row in the audit log: the body's hash and the verdict, never the body */
  auditJudge(event: JudgeAuditEvent, endpoint: string | null, ref: string | null, detail: JudgeAuditDetail): void {
    if (!event.startsWith("judge_")) throw new RelayError("invalid_params", "a judge audit event starts with judge_")
    this.audit(event, endpoint, ref, { ...detail })
  }

  /** a status message from the relay to an endpoint, about one of its held messages */
  judgeNotice(endpoint: string, text: string): void {
    this.notice(text, this.mustEndpoint(endpoint))
  }
}

/** a judge row as anyone but the human at a terminal reads it: no free text from the model or the human, no redaction kinds */
export function judgeDetailForAgents(detail: Record<string, unknown>): Record<string, unknown> {
  const { reason: _reason, redacted, ...rest } = detail
  const n = redacted && typeof redacted === "object" ? (redacted as { n?: unknown }).n : undefined
  return { ...rest, ...(typeof n === "number" ? { redacted: { n } } : {}) }
}

/** the seqs of one ack: integers, at most a page of them */
export function seqList(seqs: unknown): number[] {
  if (!Array.isArray(seqs) || seqs.some((s) => !Number.isInteger(s))) throw new RelayError("invalid_params", "seqs must be a list of integers")
  if (seqs.length > LIMITS.inboxPage) throw new RelayError("invalid_params", `at most ${LIMITS.inboxPage} seqs per ack`)
  return seqs as number[]
}

const capId = (): string => `cap_${randomHex(8)}`

/** a claim's lineage: process keys, at most ${LIMITS.lineageMax}; keys that are not full process keys stay but never place */
function lineageKeys(value: unknown): string[] {
  if (value === undefined || value === null) return []
  if (!Array.isArray(value) || value.some((key) => typeof key !== "string" || key.length > 128))
    throw new RelayError("invalid_params", "lineage is a list of process keys")
  return (value as string[]).slice(0, LIMITS.lineageMax)
}

function groupName(value: unknown): string {
  if (typeof value !== "string" || !GROUP_NAME.test(value) || value === "self")
    throw new RelayError("invalid_params", "a group name is lowercase letters, digits, . _ -")
  return value
}

function groupNames(value: unknown, where: string): string[] {
  if (value === undefined || value === null) return []
  if (!Array.isArray(value) || value.length > 16) throw new RelayError("invalid_params", `${where} is a list of at most 16 group names`)
  return [...new Set(value.map(groupName))]
}

/** a recipient briefly offline (a script between `inbox --wait` polls, a reconnecting shim) is not taken as ended before this long, unless its session ended */
const ASK_ENDED_GRACE_MS = 10_000

/** how a via record stores its worker's address, whatever user part the runner wrote: the form every version reads */
const viaKey = (remote: string): string => `me/${remote}`

/** preset and relation words a bare selector must not silently turn into `ep:<word>` */
const RESERVED_WORDS = new Set(["open", "none", "tree", "parent", "self", "root", "children", "descendants", "ancestors", "siblings", "human", "me"])

/** a selector list, a bare handle standing for `ep:<handle>` */
function selectorList(value: unknown, where: string, groupRules = false): string[] {
  if (!Array.isArray(value) || value.length > 64) throw new RelayError("invalid_params", `${where} is a list of at most 64 selectors`)
  return value.map((sel) => {
    if (typeof sel === "string" && RESERVED_WORDS.has(sel)) {
      throw new RelayError(
        "invalid_params",
        `${where}: "${sel}" is a scope word, not a handle: use --scope ${sel === "self" ? "tree" : sel} or tree:${sel === "tree" ? "self" : sel}, or ep:${sel} for an endpoint named ${sel}`,
      )
    }
    const named = typeof sel === "string" && !sel.includes(":") && validHandle(sel) ? `ep:${sel}` : sel
    if (!validSelector(named, { groupRules })) throw new RelayError("invalid_params", `${where}: ${JSON.stringify(sel)} is not a selector`)
    return named as string
  })
}

/** where a send to a `swarm spawn` that has not joined waits: a deliveries endpoint no row has, keyed by the grant */
export function pendingKey(tokenHash: string): string {
  return `spawn:${tokenHash}`
}

/** the not_found for an address the caller cannot reach, in the same words whether it is hidden or does not exist */
export function unreachable(address: unknown): RelayError {
  return new RelayError("not_found", agentNotFoundMessage(String(address), []))
}

/** Only direct resolution and scope checks carry the input target, never in the wire detail. */
export class SendTargetMiss extends RelayError {
  private constructor(
    readonly target: string,
    error: RelayError,
  ) {
    super(error.code, error.message, error.retryAfterS, error.detail)
  }

  static check<T>(address: unknown, resolve: () => T): T {
    try {
      return resolve()
    } catch (error) {
      if (typeof address === "string" && error instanceof RelayError && error.code === "not_found") throw new SendTargetMiss(address.trim(), error)
      throw error
    }
  }
}

/** a key derived from one harness process (`pid:<pid>:<start time>`): only that process's children compute it */
const PROCESS_KEY = /^pid:\d+:[A-Za-z0-9:-]{1,64}$/
/** a derived key without the start time, from a hook whose harness already exited */
const BARE_PID_KEY = /^pid:\d+$/
/** whether a row's stored wake is a broker wake ({@link BROKER_WAKES}), as SQL */
const BROKER_WAKE_SQL = `COALESCE(wake IN (${BROKER_WAKES.map((wake) => `'${wake}'`).join(", ")}), 0)`
const ANY_PROCESS_KEY = /^pid:\d+(:[A-Za-z0-9:-]{1,64})?$/

/** how a hibernation's session was started, when its ref is a revive record: the record's `via`, else the provider */
function reviveVia(ref: string | null, provider: string): string | null {
  const record = reviveRecord(ref)
  return record ? (record.via ?? provider) : null
}

/** a local agent hibernated with a revive record */
/** how many earlier wake tickets a revivable hibernation keeps valid */
const REVIVE_TICKETS_KEPT = 16

function revivable(row: EndpointRow): boolean {
  return row.kind === "agent" && row.hibernate !== null && row.revive !== null
}

/**
 * whether a connecting claim from the harness process `key` may join a session endpoint: no connection holds it, the harness process that last
 * claimed it claims again, and, once a connection held it (a token was handed out), with the same full key, which a recycled pid cannot match
 */
/** a claim from the very harness process that holds the live `row`, such as a session it restarted in process */
function reclaims(row: EndpointRow, key: string | null): boolean {
  return row.connections > 0 && key !== null && row.process === key && PROCESS_KEY.test(key)
}

function sameProcess(row: EndpointRow, key: string | null): boolean {
  if (row.connections > 0 || key === null || row.process === null) return false
  return row.token_hash === null ? sameHarness(row.process, key) : row.process === key && PROCESS_KEY.test(key)
}

const SUBAGENT_ID = /^(?=.*[A-Za-z0-9])[A-Za-z0-9_-]{1,64}$/
const SUBAGENT_TITLES_KEPT = 256

/** a title a hook offers: one line of at most the cap, credentials redacted; null when nothing is left or it still looks like a credential */
function hookTitle(text: string): string | null {
  const title = stripControl(redactSecrets(text.slice(0, 4096).replace(/\s+/g, " ").trim()))
    .slice(0, TITLE_CHARS)
    .trim()
  return title && !findSecret(title) ? title : null
}

/** a claim's subagent: an id of letters, digits, `_` and `-` (Claude Code's are hex), an optional type, and `stop` for its stop's claim */
function subagentOf(value: unknown): { id: string; type?: string; stop?: true } | undefined {
  if (value === undefined || value === null) return undefined
  const { id, type, stop } = (typeof value === "object" ? value : {}) as { id?: unknown; type?: unknown; stop?: unknown }
  if (typeof id !== "string" || !SUBAGENT_ID.test(id)) throw new RelayError("invalid_params", "subagent is {id, type}: id letters, digits, _ and -")
  if (type !== undefined && (typeof type !== "string" || type.length > 64))
    throw new RelayError("invalid_params", "subagent type is a name of at most 64 characters")
  if (stop !== undefined && typeof stop !== "boolean") throw new RelayError("invalid_params", "subagent stop is true or false")
  return { id, ...(type ? { type } : {}), ...(stop ? { stop: true as const } : {}) }
}

/** a subagent type's short name: `gp` for general-purpose, else its first word (split at non-alphanumerics and camelCase humps) lowercased, `agent` for none */
function subagentKind(type: string | undefined): string {
  if (type?.toLowerCase() === "general-purpose") return "gp"
  const word = (type ?? "")
    .replace(/([a-z0-9])([A-Z])/g, "$1 $2")
    .split(/[^A-Za-z0-9]+/)
    .find(Boolean)
  return word ? word.toLowerCase().slice(0, 16) : "agent"
}

/** the line a held spawn's handback ends with: a durable hold's revives the worker after the hold lets go, a plain one's only until then */
function heldLine(address: string, durable: boolean): string {
  return durable
    ? `${address} stays resumable: message it to resume its session`
    : `${address} stays resumable until its spawn's idle time runs out: message it before then to resume its session`
}

/** `<root handle>-<short type>-<first 4 alphanumerics of id>`, the root's part clipped so the whole leaves room for a `-<n>` suffix */
export function subagentHandle(root: string, subagent: { id: string; type?: string }): string {
  const tail = `-${subagentKind(subagent.type)}-${subagent.id
    .toLowerCase()
    .replace(/[^a-z0-9]/g, "")
    .slice(0, 4)}`
  return `${root.slice(0, 58 - tail.length).replace(/[-.]+$/, "")}${tail}`
}

function treeRelation(sel: string): boolean {
  return sel.startsWith("tree:")
}

function namedFleet(sel: string): boolean {
  return sel.startsWith("fleet:") && sel !== "fleet:*"
}

function sessionRuleSelectors({ rules, groups }: ScopeNode): string[] {
  const sels = [...(rules.in ?? []), ...(rules.out ?? [])]
  for (const group of groups) {
    for (const entry of group.in ?? []) sels.push(entry.sel)
    for (const entry of group.out ?? []) sels.push(entry.sel)
  }
  return sels
}

/** Cap ids are local to the row. Each restriction must survive with the same issuer and no additional selectors. */
function preservesCaps(tool: ScopeCaps, hook: ScopeCaps): boolean {
  const subset = (next: ScopeEntry[], prev: ScopeEntry[]) =>
    next.every((n) => prev.some((p) => p.sel === n.sel && p.via === n.via && p.group === n.group && p.base === n.base && p.member === n.member))
  return (
    tool.caps.every((a) => hook.caps.some((b) => b.dir === a.dir && b.by === a.by && subset(b.sels, a.sels))) &&
    Object.entries(hook.allow).every(([key, entries]) => subset(entries, tool.allow[key] ?? [])) &&
    (hook.lifted ?? []).every((dir) => tool.lifted?.includes(dir))
  )
}

function normalizedRules(rules: string): string {
  return JSON.stringify(JSON.parse(rules), (_, value: unknown) => {
    if (!value || typeof value !== "object" || Array.isArray(value)) return value
    const record = value as Record<string, unknown>
    return Object.fromEntries(
      Object.keys(record)
        .sort()
        .map((key) => [key, record[key]]),
    )
  })
}

function bareBinding(row: EndpointRow): boolean {
  return BARE_PID_KEY.test(row.process ?? "") || BARE_PID_KEY.test(row.session ?? row.session_key ?? "")
}

function reportKey(process: string | null, session: string | null): string {
  return JSON.stringify([process, session])
}

function reportThread(row?: EndpointRow, from?: EndpointRow, launch?: string | null): string | null {
  const current = row?.hook_reported ? row : undefined
  const carried = from?.hook_reported ? from : undefined
  if (current || carried) return current?.report_session ?? carried?.report_session ?? null
  return launch ?? row?.report_session ?? from?.report_session ?? null
}

function staleReports(row: EndpointRow): boolean {
  return !!(row.tool_reported || row.hook_reported || row.report_session) && row.report_key !== reportKey(row.process, row.session ?? row.session_key)
}

function missingHook(row: EndpointRow): boolean {
  return (
    !!row.tool_reported &&
    !row.hook_reported &&
    row.harness === "codex" &&
    localAgent(row) &&
    !subSession(row) &&
    !row.hibernate &&
    !bareBinding(row) &&
    !staleReports(row)
  )
}

function subSession(row: EndpointRow): boolean {
  return !!(row.session?.startsWith("sub:") || row.session_key?.startsWith("sub:"))
}

function sessionAgent(row: EndpointRow): boolean {
  return localAgent(row) && row.harness === "claude-code" && !subSession(row) && !row.hibernate && !row.wake_ticket && !row.wake_tickets && !row.hold_ref
}

function toolHolder(row: EndpointRow): boolean {
  return row.token_hash !== null || row.connections > 0
}

function mcpWake(row: EndpointRow): boolean {
  return row.wake === "channels" || row.wake === "claude-inbox"
}

function discoveryHook(row: EndpointRow): boolean {
  if (row.hook_seen === null || row.wakers) return false
  return !wakeOf(row) || (!row.connections && row.token_hash !== null && !row.harness_session && !row.surface && mcpWake(row))
}

function verifiedProcessWithoutSessionId(row: EndpointRow, live: Map<string, SessionPresence>, observed: ProcessObservation): boolean {
  return (
    !!row.process &&
    (row.session ?? row.session_key) === row.process &&
    derivedKeys(row) &&
    !live.get(row.id)?.draining &&
    !rowSessions(row, live).size &&
    !!canonical(row.process, row.process_key, observed)
  )
}

function possibleSplit(hook: EndpointRow, tool: EndpointRow, live: Map<string, SessionPresence>, observed: ProcessObservation): boolean {
  if (hook.process === tool.process || (hook.harness_session !== null && tool.harness_session !== null)) return false
  const quiet = live.get(hook.id)
  const active = live.get(tool.id)
  if (hook.connections || hook.wakers || wakeOf(hook) || quiet?.connections || quiet?.wakers) return false
  if (!tool.connections || !tool.wakers || !mcpWake(tool) || !active?.countedWaker || !active.connections || !active.wakers) return false
  const ids = new Set<string>()
  for (const row of [hook, tool]) {
    if (!row.process || (row.session ?? row.session_key) !== row.process || !derivedKeys(row) || live.get(row.id)?.draining) return false
    if (live.get(row.id)?.processKeys?.some((key) => key !== observed.key)) return false
    if (!oldEnough(row, observed) || !canonical(row.process, row.process_key, observed)) return false
    for (const id of rowSessions(row, live)) {
      if (!HARNESS_SESSION.test(id)) return false
      ids.add(id)
    }
  }
  return ids.size <= 1
}

function candidate(row: EndpointRow): boolean {
  // The socket that requested leave can remain connected after its token was cleared.
  if (!row.token_hash && !row.session && !row.session_key && row.hook_seen === null && row.hook_ended !== null) return false
  return sessionAgent(row) && !!(row.session || row.session_key || toolHolder(row))
}

const retryLiteralClaim = Symbol("retry literal claim")

function hookForTransfer(attempt: SessionAttempt | undefined, id: string, key: string | null): EndpointRow | undefined {
  if (!attempt || attempt.mode === "hook" || attempt.direct || !key) return
  const hooks = attempt.before.filter(
    (row) =>
      row.id !== id &&
      row.process === attempt.process &&
      candidate(row) &&
      !toolHolder(row) &&
      !row.wakers &&
      row.hook_seen !== null &&
      (row.session ?? row.session_key) === key,
  )
  return hooks.length === 1 ? hooks[0] : undefined
}

function plausible(key: string | null, observed?: ProcessObservation): boolean {
  return !!key && (observed ? !!canonical(key, null, observed, true) : !!processPid(key))
}

function needsAgeCheck(row: EndpointRow): boolean {
  return !!row.process && !row.process_key && !canonicalPid(row.process)
}

function oldEnough(row: EndpointRow, observed: ProcessObservation): boolean {
  return Number.isSafeInteger(row.created_at) && row.created_at >= 1000 * observed.seconds
}

function derivedKeys(row: EndpointRow): boolean {
  return (!row.session || row.session === row.process) && (!row.session_key || row.session_key === row.process)
}

function rowSessions(row: EndpointRow, live: Map<string, SessionPresence>): Set<string> {
  const values = new Set(live.get(row.id)?.sessions ?? [])
  if (row.surface) values.add(row.surface)
  if (row.harness_session) values.add(row.harness_session)
  return values
}

function skewPair(
  rows: EndpointRow[],
  live: Map<string, SessionPresence>,
  observed: ProcessObservation | undefined,
  holders: string[],
  owner?: string,
  attempt?: SessionAttempt,
): SessionPair | undefined {
  if (!observed || rows.length !== 2) return
  const tool = rows.find(toolHolder)
  const hook = rows.find((row) => !toolHolder(row))
  if (!tool || !hook || tool.process === hook.process || hook.wakers || wakeOf(hook)) return
  if (owner !== undefined ? owner !== hook.id : hook.hook_seen === null) return
  const key = hook.session ?? hook.session_key
  const session = hook.harness_session
  if (!key || !session || !HARNESS_SESSION.test(session)) return
  const evidence = attempt?.evidence
  if (attempt && (!evidence || (attempt.session && attempt.session !== evidence.caller) || !canonical(evidence.caller, evidence.hint, observed, true))) return
  if ((attempt?.harnessSession && attempt.harnessSession !== session) || (evidence?.eventSession && evidence.eventSession !== session)) return
  if (holders.some((id) => id !== tool.id && id !== hook.id)) return
  if (evidence && evidence.rows.length !== 2) return
  const allowEarlier = !attempt || attempt.mode === "resume" || attempt.harnessSession === session || evidence?.eventSession === session
  if (!allowEarlier && !Number.isSafeInteger(1000 * observed.seconds)) return
  for (const row of rows) {
    const prior = evidence ? evidence.rows.find((old) => old.id === row.id) : row
    if (!prior || prior.process !== row.process || toolHolder(prior) !== toolHolder(row) || live.get(row.id)?.draining) return
    if (row.id === hook.id && (prior.wakers || wakeOf(prior) || (prior.session ?? prior.session_key) !== key)) return
    if (!allowEarlier && !oldEnough(prior, observed)) return
    for (const side of [prior, row]) {
      if (!candidate(side) || !side.process || !derivedKeys(side)) return
      if (side.harness_session !== session || [...rowSessions(side, live)].some((value) => value !== session)) return
      if (!canonical(side.process, side.process_key, observed, true)) return
    }
  }
  return { tool, hook, key }
}

function sessionPair(rows: EndpointRow[], live: Map<string, SessionPresence>, owner?: string, attempt?: SessionAttempt): SessionPair | undefined {
  const evidence = attempt?.evidence
  if (evidence?.skew) return skewPair(rows, live, evidence.observed, evidence.holders, owner, attempt)
  const cohort = rows.filter(candidate)
  if (cohort.length !== 2) return
  const tool = cohort.find(toolHolder)
  const hook = cohort.find((row) => !toolHolder(row))
  if (!tool || !hook || !tool.process || !PROCESS_KEY.test(tool.process) || tool.process !== hook.process) return
  // A token alone still qualifies, but a draining socket owes its original row a disconnect.
  if (live.get(tool.id)?.draining || live.get(hook.id)?.draining) return
  if (hook.wakers || (owner !== undefined ? owner !== hook.id : hook.hook_seen === null)) return
  const key = hook.session ?? hook.session_key
  if (!key || (attempt?.session && attempt.session !== key)) return
  const sessions = new Set([attempt?.harnessSession, ...[tool, hook].flatMap((row) => live.get(row.id)?.sessions ?? [])].filter(Boolean))
  for (const row of [tool, hook, ...(attempt?.before ?? [])]) {
    if (row.id !== tool.id && row.id !== hook.id) {
      if (candidate(row)) return
      continue
    }
    if (!sessionAgent(row) || (row.session && row.session !== key) || (row.session_key && row.session_key !== key)) return
    if (row.id === hook.id && (toolHolder(row) || row.wakers)) return
    if (row.harness_session) sessions.add(row.harness_session)
    if (row.surface) sessions.add(row.surface)
  }
  if (attempt?.holders.some((id) => id !== tool.id && id !== hook.id)) return
  if (sessions.size > 1) {
    for (const row of [tool, hook]) {
      const prior = attempt?.before.find((old) => old.id === row.id) ?? row
      if ((prior.session ?? prior.session_key) !== key) return
    }
  }
  return { tool, hook, key }
}

function localAgent(row: EndpointRow): boolean {
  return row.kind === "agent" && !(row as EndpointRow & { remote?: string }).remote && !row.handle.startsWith(GONE_PREFIX) && !row.handle.startsWith("gone:")
}

/** two keys of one harness process: equal, or a bare `pid:<pid>` and a full key of that pid */
function sameHarness(a: string, b: string): boolean {
  return a === b || (BARE_PID_KEY.test(a) && b.startsWith(`${a}:`)) || (BARE_PID_KEY.test(b) && a.startsWith(`${b}:`))
}

/** a row's stored wake when it is a known one other than `none` */
function wakeOf(row: EndpointRow): Wake | null {
  return row.wake && row.wake !== "none" && WAKES.includes(row.wake as Wake) ? (row.wake as Wake) : null
}

/** a connection's presence by its last request; without one, a hook's by the last time a hook reported */
/**
 * whether the harness process holding a background session's origin endpoint `held` still runs that session: its hooks reported after the
 * fork's endpoint was created at `since`, or, at the claim that `created` it, within LIMITS.restartGraceS before
 */
function busySince(held: EndpointRow, since: number, created: boolean, now: number): boolean {
  const seen = held.hook_seen ?? 0
  return seen > since || (created && seen >= now - LIMITS.restartGraceS * 1000)
}

function presenceOf(row: EndpointRow, now: number): Presence {
  if (row.connections > 0) return (row.last_seen ?? 0) >= now - LIMITS.onlineWithinS * 1000 ? "online" : "idle"
  if (!row.hook_seen) return "offline"
  if (row.hook_seen >= now - LIMITS.hookOnlineS * 1000) return "online"
  return row.hook_seen >= now - LIMITS.hookIdleS * 1000 ? "idle" : "offline"
}

/**
 * a wake whose waker holds a live connection, on a row not hibernated: a message wakes it, so its stop need not wait on its workers. A spawn's
 * hold does not count, since a held worker's run that ends hands back to its parent
 */
function wakes(row: EndpointRow): boolean {
  const wake = wakeOf(row)
  return wake !== null && wake !== "spawn-resume" && row.wakers > 0 && !row.hibernate
}

function hasPush(row: EndpointRow, declined: boolean): boolean {
  return (row.wakers > 0 && wakeOf(row) !== null) || (!declined && (row.hibernate !== null || (brokerWake(row) && !!row.harness_session)))
}

function activeHookTurn(row: EndpointRow, now: number): boolean {
  return row.hook_seen !== null && row.hook_turn !== null && row.hook_turn >= now - LIMITS.hookIdleS * 1000
}

/** a wake with a live waker, or a hook waker that left within LIMITS.restartGraceS */
function waking(row: EndpointRow, now: number): boolean {
  return wakeOf(row) !== null && (row.wakers > 0 || (row.waker_left ?? 0) >= now - LIMITS.restartGraceS * 1000)
}

/** a done row a message still resumes: held by its spawn, or hibernated by a provider that has not declined this sender */
function resumes(row: EndpointRow, declined: boolean): boolean {
  return row.hibernate !== null ? !declined : row.wake === "spawn-resume" && row.wakers > 0
}

/** whether the broker itself wakes the row, which is not hibernated, through its waker named after the row's wake */
function brokerWake(row: EndpointRow): boolean {
  return row.hibernate === null && row.wake !== null && BROKER_WAKES.includes(row.wake as Wake)
}

/**
 * a row kept for another harness session than `harnessSession`, by its broker wake or because the claim's harness instance `process` holds
 * it (another thread of a shared app server): a claim never takes it by its handle
 */
/**
 * whether a released `held` is kept from a claim by the harness session its last tool surface stored: for a claim with neither a name nor a
 * grant (`derived`), another one its hooks did not report as the claim's since; for an older surface's claim (`older`) from its harness
 * instance, the claim's own
 */
function storedElsewhere(held: EndpointRow, fields: { harness_session?: string | null; process: string | null }, older: boolean, derived: boolean): boolean {
  const session = fields.harness_session ?? null
  if (session === null || held.surface === null) return false
  if (held.surface !== session) return derived && held.harness_session !== session
  return older && fields.process !== null && held.process === fields.process
}

function otherSession(row: EndpointRow, harnessSession: string | null | undefined, process: string | null): boolean {
  if (row.harness_session === null || !harnessSession || row.harness_session === harnessSession) return false
  return brokerWake(row) || (process !== null && row.process !== null && sameHarness(row.process, process))
}

/**
 * a row whose hooks reported a harness session other than the claimant's own and its origin, for a claimant that reports one: a claim
 * without a harness session (a harness whose claims carry none) cannot tell its own session's row from another's
 */
function foreign(row: EndpointRow, claimant: { harness_session?: string | null; harness_origin?: string | null }): boolean {
  const own = claimant.harness_session ?? null
  return own !== null && row.harness_session !== null && row.harness_session !== own && row.harness_session !== (claimant.harness_origin ?? null)
}

/** two harness names of one provider: equal, or the same name before a `-` (`codex` and `codex-desktop`) */
function sameProvider(a: string | null, b: string): boolean {
  return a !== null && a.split("-")[0] === b.split("-")[0]
}

/**
 * the presence an endpoint shows: a provider's hibernated session is `hibernated` whatever its connections say; one its waker can wake is at
 * least idle, though its session's own presence decayed
 */
function shownPresence(row: EndpointRow, now: number): Presence {
  if (row.hibernate) return "hibernated"
  const presence = presenceOf(row, now)
  return presence === "offline" && waking(row, now) ? "idle" : presence
}

function pairKey(a: string, b: string): string {
  return a < b ? `${a}|${b}` : `${b}|${a}`
}
