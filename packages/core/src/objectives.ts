import { finalSend } from "./obj-provider"
import {
  addDays,
  checkFilter,
  checkSort,
  cut,
  DATE,
  dateValue,
  decodeCursor,
  EXT_KEY,
  EXTERNAL_VALUE,
  encodeCursor,
  parseObjQuery,
  prefixEnd,
  priorityOf,
  prioRank,
  queryTokens,
  rankAfter,
  rankBetween,
  termsOf,
  timeValue,
  timestampMs,
  todayIn,
} from "./obj-query"
import {
  addContributors,
  checkReviewDefaults,
  checkReviewWrite,
  handbackNotice,
  type HandbackOp,
  handbackReviewer,
  protectCompleted,
  requestOnHandback,
  reviewChildAdded,
  reviewDispatch,
  reviewEvent,
  dismissalCause,
  linkChangesMaterial,
  peerReviewGroup,
  type RoundEvent,
  homeReviewer,
  independentReviewer,
  type MaterialLink,
  NO_REVIEW,
  UNKNOWN_CONTROLLER,
  requireApproval,
  reviewCandidate,
  reviewMaterial,
  reviewPolicy,
  sendBackPatch,
} from "./obj-review"
import {
  OBJ_LIMITS,
  type ObjAccess,
  type ObjCaller,
  type ObjCategory,
  type ObjCond,
  type ObjCycleSettings,
  type ObjCycleView,
  type ObjEvent,
  type ObjEventType,
  type ObjExternal,
  type ObjExternalMap,
  type ObjFilter,
  type ObjHealth,
  type ObjItemView,
  type ObjKind,
  type ObjLabel,
  type ObjLimits,
  type ObjMirrorSettings,
  type ObjNotification,
  type ObjPrincipals,
  type ObjPrincipalView,
  type ObjReason,
  type ObjRecordType,
  type ObjReview,
  type ObjReviewPolicy,
  type ObjReviewSummary,
  type ObjRole,
  type ObjRollup,
  type ObjSort,
  type ObjSpaceSettings,
  type ObjSpaceView,
  type ObjState,
  type ObjStatus,
} from "./obj-types"
import { LIMITS, RelayError } from "./protocol"
import { one, type Sql, type SqlValue } from "./sql"

// biome-ignore lint/suspicious/noConfusingVoidType: existing hosts deliver without reporting acceptance
type StatusResult = boolean | void

/** what an engine needs from the broker or hub around it */
export interface ObjHost {
  /** `local` on a broker, the org handle on a hub */
  home(): string
  /** Install persistent review guards in the home SQLite store. */
  sqliteReviewGuards?: boolean
  /** Compatibility alias for sqliteReviewGuards. */
  localSqlite?: boolean
  /** whether an address's first segment names this home */
  isHome(segment: string): boolean
  now(): number
  hash(value: string): string
  /** a principal by id, null when unknown */
  principal(id: string): ObjPrincipalView | null
  /** a principal from an id, an address or `member:<name>`; `me` is resolved before */
  resolve(input: string, caller?: ObjCaller): string | null
  /** Absent on hosts that do not serve independent review. */
  controller?(principal: string): string | null
  contributionController?(principal: string): string | null
  verifiedRoot?(endpoint: string): boolean
  /** Changes with placement, retirement, authority or controller bindings. */
  identityRevision?(): number
  humanCount?(): number
  reviews?: boolean
  /** spawn ancestors of an agent endpoint, nearest first */
  ancestors(endpoint: string): string[]
  /** all descendants of the changed endpoints, or null if the host cannot bound them */
  descendants?(endpoints: string[]): string[] | null
  /** runs a page of eligibility checks with the host's identity facts loaded together */
  reviewPass?(principals: string[], check: () => void): void
  /** whether agent `a` has authority over endpoint `b` (SPEC 10.6): an ancestor, or an admin of its tree or of a group it is in */
  authority(a: string, b: string): boolean
  /** whether a principal is a steward of the home: the broker's human, or an owner or admin of the account */
  steward(principal: string): boolean
  /** the agents a human counts as theirs (`my_agents`), or `all` for every agent of the home */
  myAgents(caller: ObjCaller): string[] | "all"
  /** a credential found in text, or null */
  secret(text: string): string | null
  /** A status message to agents. Hosts can return false when all recipients refuse. */
  deliver(delivery: {
    actor: string
    to: string[]
    text: string
    via: string
    obj: { space: string; item: string; seq: number; type: ObjEventType }
  }): StatusResult
  /** what the host knows of an endpoint for wakes and side chats, null when unknown */
  endpoint(id: string): ObjEndpointState | null
  /**
   * a message to an endpoint as `actor` (an agent's endpoint, else the home's human): an ask, a wake or a chat turn. `strict` refuses as a
   * send does; otherwise a refused recipient throws too, and the engine skips it
   */
  request(d: {
    actor: string
    to: string
    kind: "request" | "message"
    text: string
    thread: string
    via: string | null
    obj: { space: string; item: string; seq: number; type: ObjEventType } | null
    strict: boolean
    chat?: boolean
  }): { id: string }
  /** text with credentials redacted */
  redact(text: string): string
  /** starts a side chat's launcher on the source endpoint's machine, after the start commits */
  startChat(chat: {
    chat: string
    source: string
    source_rev?: string
    source_link?: string
    endpoint: string
    mode: string
    seed: string
    item: string
    at_seq: number
    /** the one-time launch credential the launcher presents with `obj_chat_state`; never stored, only its hash */
    token: string
    harness: string | null
    session: string | null
    transcript: string | null
    cwd: string | null
  }): void
  /** a side chat message, streamed to the chat's owner and the space's admins only */
  chatMessage(m: { chat: string; owner: string; space: string; message: Record<string, unknown> }): void
  /** deletes the ordinary messages of a thread, and their deliveries */
  purgeThread(thread: string): void
  /** stops an ended side chat's launcher */
  endChat(chat: { chat: string; endpoint: string; machine: string | null }): void
  /**
   * an event, for live watchers once its change commits; `item` is the item's id. This and the chat callbacks above throw only for a failure
   * expected to pass: the callback is made again at the next flush and holds back the later ones meanwhile
   */
  emit(event: { space: string; seq: number; event: ObjEvent; item: string | null }): void
}

export const OBJ_SCHEMA: readonly string[] = [
  `CREATE TABLE IF NOT EXISTS obj_spaces (id TEXT PRIMARY KEY, slug TEXT NOT NULL UNIQUE, key TEXT NOT NULL UNIQUE, name TEXT NOT NULL, description TEXT NOT NULL,
    access TEXT NOT NULL, timezone TEXT NOT NULL, cycles TEXT, settings TEXT NOT NULL, states TEXT NOT NULL, next_number INTEGER NOT NULL, seq INTEGER NOT NULL,
    checked_on TEXT, created_at INTEGER NOT NULL, created_by TEXT NOT NULL, archived_at INTEGER)`,
  `CREATE TABLE IF NOT EXISTS obj_members (space TEXT NOT NULL, principal TEXT NOT NULL, role TEXT NOT NULL, tree INTEGER NOT NULL, added_by TEXT NOT NULL,
    added_at INTEGER NOT NULL, PRIMARY KEY (space, principal))`,
  `CREATE INDEX IF NOT EXISTS obj_members_principal ON obj_members (principal)`,
  `CREATE TABLE IF NOT EXISTS obj_items (id TEXT PRIMARY KEY, space TEXT NOT NULL, number INTEGER NOT NULL, kind TEXT NOT NULL, slug TEXT, title TEXT NOT NULL,
    body TEXT NOT NULL, state TEXT, status TEXT, state_cat TEXT NOT NULL, priority INTEGER NOT NULL, prio_rank INTEGER NOT NULL, estimate REAL, due TEXT,
    start_on TEXT, target_on TEXT, owner TEXT, agent TEXT, creator TEXT NOT NULL, parent TEXT, project TEXT, path TEXT NOT NULL, depth INTEGER NOT NULL,
    cycle TEXT, milestone TEXT, members TEXT, rank TEXT NOT NULL, ext_key TEXT, last_agent TEXT, health TEXT, health_at INTEGER,
    r_issues INTEGER NOT NULL DEFAULT 0, r_completed INTEGER NOT NULL DEFAULT 0, r_started INTEGER NOT NULL DEFAULT 0, r_canceled INTEGER NOT NULL DEFAULT 0,
    p_total REAL NOT NULL DEFAULT 0, p_completed REAL NOT NULL DEFAULT 0, p_started REAL NOT NULL DEFAULT 0, p_canceled REAL NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, started_at INTEGER, completed_at INTEGER, canceled_at INTEGER, archived_at INTEGER,
    version INTEGER NOT NULL, review_contributors TEXT NOT NULL DEFAULT '[]', child_epoch INTEGER NOT NULL DEFAULT 0 CHECK(child_epoch >= 0))`,
  `CREATE TABLE IF NOT EXISTS obj_review_policy (space TEXT PRIMARY KEY, generation INTEGER NOT NULL DEFAULT 0)`,
  `CREATE TABLE IF NOT EXISTS obj_review_items (item TEXT PRIMARY KEY, latest_id TEXT NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS obj_reviews (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, requested_by TEXT NOT NULL,
    reviewer TEXT NOT NULL, reviewer_controller TEXT NOT NULL, version INTEGER NOT NULL, material TEXT NOT NULL, generation INTEGER NOT NULL,
    request_seq INTEGER NOT NULL, requested_at INTEGER NOT NULL, request_note TEXT, state TEXT NOT NULL, decided_at INTEGER, decision TEXT,
    comment TEXT, dismissed_at INTEGER, dismissal TEXT, used_version INTEGER, UNIQUE(space, request_seq))`,
  `CREATE INDEX IF NOT EXISTS obj_reviews_item ON obj_reviews (item, request_seq)`,
  `CREATE INDEX IF NOT EXISTS obj_reviews_reviewer ON obj_reviews (reviewer, state, item)`,
  `CREATE INDEX IF NOT EXISTS obj_reviews_space ON obj_reviews (space, state, item)`,
  `CREATE INDEX IF NOT EXISTS obj_reviews_open ON obj_reviews (item) WHERE used_version IS NULL AND state IN ('requested', 'approved')`,
  `CREATE UNIQUE INDEX IF NOT EXISTS obj_items_number ON obj_items (space, number)`,
  `CREATE UNIQUE INDEX IF NOT EXISTS obj_items_ext ON obj_items (space, ext_key) WHERE ext_key IS NOT NULL`,
  `CREATE INDEX IF NOT EXISTS obj_items_updated ON obj_items (space, archived_at, state_cat, updated_at, id)`,
  `CREATE INDEX IF NOT EXISTS obj_items_space_updated ON obj_items (space, updated_at, id)`,
  `CREATE INDEX IF NOT EXISTS obj_items_owner ON obj_items (space, owner, state_cat)`,
  `CREATE INDEX IF NOT EXISTS obj_items_agent ON obj_items (space, agent, state_cat)`,
  `CREATE INDEX IF NOT EXISTS obj_items_agent_only ON obj_items (agent)`,
  `CREATE INDEX IF NOT EXISTS obj_items_last_agent ON obj_items (last_agent) WHERE last_agent IS NOT NULL`,
  `CREATE INDEX IF NOT EXISTS obj_items_owner_only ON obj_items (owner)`,
  `CREATE INDEX IF NOT EXISTS obj_items_parent ON obj_items (space, parent, rank)`,
  `CREATE INDEX IF NOT EXISTS obj_items_path ON obj_items (space, path)`,
  `CREATE INDEX IF NOT EXISTS obj_items_cycle ON obj_items (space, cycle)`,
  `CREATE INDEX IF NOT EXISTS obj_items_milestone ON obj_items (space, milestone)`,
  `CREATE INDEX IF NOT EXISTS obj_items_due ON obj_items (space, due)`,
  `CREATE INDEX IF NOT EXISTS obj_items_due_order ON obj_items (space, (due IS NULL), IFNULL(due, ''), id)`,
  `CREATE INDEX IF NOT EXISTS obj_items_priority ON obj_items (space, prio_rank, id)`,
  `CREATE INDEX IF NOT EXISTS obj_items_rank ON obj_items (space, rank, id)`,
  `CREATE TABLE IF NOT EXISTS obj_item_labels (item TEXT NOT NULL, label TEXT NOT NULL, space TEXT NOT NULL, PRIMARY KEY (item, label))`,
  `CREATE INDEX IF NOT EXISTS obj_item_labels_label ON obj_item_labels (space, label, item)`,
  `CREATE TABLE IF NOT EXISTS obj_initiative_projects (initiative TEXT NOT NULL, project TEXT NOT NULL, PRIMARY KEY (initiative, project))`,
  `CREATE INDEX IF NOT EXISTS obj_initiative_projects_project ON obj_initiative_projects (project)`,
  `CREATE TABLE IF NOT EXISTS obj_records (id TEXT PRIMARY KEY, space TEXT, item TEXT, type TEXT NOT NULL, position REAL NOT NULL, data TEXT NOT NULL,
    created_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, archived_at INTEGER)`,
  `CREATE INDEX IF NOT EXISTS obj_records_space ON obj_records (space, type, position)`,
  `CREATE INDEX IF NOT EXISTS obj_records_item ON obj_records (item, type, created_at)`,
  `CREATE TABLE IF NOT EXISTS obj_comments (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, author TEXT NOT NULL, body TEXT NOT NULL,
    reply_to TEXT, created_at INTEGER NOT NULL, edited_at INTEGER, deleted_at INTEGER, kind TEXT NOT NULL DEFAULT 'comment', error TEXT)`,
  `CREATE INDEX IF NOT EXISTS obj_comments_item ON obj_comments (item, created_at, id)`,
  `CREATE TABLE IF NOT EXISTS obj_relations (id TEXT PRIMARY KEY, space TEXT NOT NULL, type TEXT NOT NULL, src TEXT NOT NULL, dst TEXT NOT NULL,
    created_by TEXT NOT NULL, created_at INTEGER NOT NULL, removed_at INTEGER)`,
  `CREATE UNIQUE INDEX IF NOT EXISTS obj_relations_pair ON obj_relations (type, src, dst)`,
  `CREATE INDEX IF NOT EXISTS obj_relations_dst ON obj_relations (dst, type)`,
  `CREATE TABLE IF NOT EXISTS obj_links (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, url TEXT NOT NULL, kind TEXT NOT NULL, title TEXT NOT NULL,
    meta TEXT NOT NULL, created_by TEXT NOT NULL, created_at INTEGER NOT NULL, updated_at INTEGER NOT NULL, removed_at INTEGER)`,
  `CREATE UNIQUE INDEX IF NOT EXISTS obj_links_url ON obj_links (item, url)`,
  `CREATE TABLE IF NOT EXISTS obj_subs (target TEXT NOT NULL, principal TEXT NOT NULL, space TEXT NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (target, principal))`,
  `CREATE INDEX IF NOT EXISTS obj_subs_principal ON obj_subs (principal)`,
  `CREATE TABLE IF NOT EXISTS obj_events (space TEXT NOT NULL, seq INTEGER NOT NULL, id TEXT NOT NULL, at INTEGER NOT NULL, actor TEXT NOT NULL, item TEXT,
    type TEXT NOT NULL, changes TEXT, record TEXT, summary TEXT NOT NULL, PRIMARY KEY (space, seq))`,
  `CREATE INDEX IF NOT EXISTS obj_events_item ON obj_events (item, seq)`,
  `CREATE TABLE IF NOT EXISTS obj_notifs (id TEXT PRIMARY KEY, principal TEXT NOT NULL, space TEXT NOT NULL, item TEXT NOT NULL, event TEXT NOT NULL,
    seq INTEGER NOT NULL, reason TEXT NOT NULL, actor TEXT NOT NULL, summary TEXT NOT NULL, created_at INTEGER NOT NULL, read_at INTEGER,
    snoozed_until INTEGER, archived_at INTEGER)`,
  `CREATE INDEX IF NOT EXISTS obj_notifs_principal ON obj_notifs (principal, archived_at, created_at, id)`,
  `CREATE INDEX IF NOT EXISTS obj_notifs_read ON obj_notifs (principal, read_at)`,
  `CREATE TABLE IF NOT EXISTS obj_terms (space TEXT NOT NULL, term TEXT NOT NULL, item TEXT NOT NULL, title INTEGER NOT NULL, PRIMARY KEY (space, term, item))`,
  `CREATE INDEX IF NOT EXISTS obj_terms_item ON obj_terms (item)`,
  `CREATE TABLE IF NOT EXISTS obj_idem (caller TEXT NOT NULL, client_id TEXT NOT NULL, payload_hash TEXT NOT NULL, result TEXT NOT NULL,
    created_at INTEGER NOT NULL, PRIMARY KEY (caller, client_id))`,
  `CREATE TABLE IF NOT EXISTS obj_grant_receipts (scope TEXT NOT NULL, op_id TEXT NOT NULL, inputs TEXT NOT NULL, answer TEXT NOT NULL,
    expires_at INTEGER NOT NULL, PRIMARY KEY (scope, op_id))`,
  `CREATE INDEX IF NOT EXISTS obj_grant_expiry ON obj_grant_receipts (expires_at)`,
  `CREATE TABLE IF NOT EXISTS obj_wakes (item TEXT NOT NULL, at INTEGER NOT NULL, by TEXT NOT NULL, reason TEXT NOT NULL, outcome TEXT NOT NULL)`,
  `CREATE INDEX IF NOT EXISTS obj_wakes_item ON obj_wakes (item, at)`,
  `CREATE INDEX IF NOT EXISTS obj_wakes_by ON obj_wakes (by, at)`,
  `CREATE TABLE IF NOT EXISTS obj_asks (message TEXT PRIMARY KEY, item TEXT NOT NULL, comment TEXT NOT NULL, asker TEXT NOT NULL, target TEXT NOT NULL,
    created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL)`,
  `CREATE TABLE IF NOT EXISTS obj_chats (id TEXT PRIMARY KEY, space TEXT NOT NULL, item TEXT NOT NULL, started_by TEXT NOT NULL, harness TEXT, mode TEXT NOT NULL,
    machine TEXT, source TEXT NOT NULL, endpoint TEXT NOT NULL, endpoint_id TEXT, launch_hash TEXT NOT NULL, state TEXT NOT NULL, reason TEXT, at_seq INTEGER NOT NULL, created_at INTEGER NOT NULL,
    last_at INTEGER NOT NULL, ended_at INTEGER, purged_at INTEGER)`,
  `CREATE INDEX IF NOT EXISTS obj_chats_item ON obj_chats (item, created_at)`,
  `CREATE INDEX IF NOT EXISTS obj_chats_owner ON obj_chats (started_by, state)`,
  `CREATE TABLE IF NOT EXISTS obj_chat_messages (chat TEXT NOT NULL, seq INTEGER NOT NULL, from_kind TEXT NOT NULL, by TEXT NOT NULL, text TEXT NOT NULL,
    at INTEGER NOT NULL, PRIMARY KEY (chat, seq))`,
  `CREATE TABLE IF NOT EXISTS obj_cycle_days (cycle TEXT NOT NULL, date TEXT NOT NULL, points REAL NOT NULL, completed REAL NOT NULL, started REAL NOT NULL,
    PRIMARY KEY (cycle, date))`,
  `CREATE TABLE IF NOT EXISTS obj_external (space TEXT NOT NULL, target TEXT NOT NULL, kind TEXT NOT NULL, system TEXT NOT NULL, ext_id TEXT NOT NULL,
    url TEXT, synced_version TEXT, synced_at INTEGER, PRIMARY KEY (space, target, system))`,
  `CREATE UNIQUE INDEX IF NOT EXISTS obj_external_id ON obj_external (system, ext_id, space, kind)`,
  `CREATE INDEX IF NOT EXISTS obj_external_target ON obj_external (target, kind)`,
]

/** columns added after a table's first release: added to an older table on migration */
const OBJ_COLUMNS: [string, string, string][] = [
  ["obj_items", "ext_key", "TEXT"],
  ["obj_items", "last_agent", "TEXT"],
  ["obj_items", "review_contributors", "TEXT NOT NULL DEFAULT '[]'"],
  ["obj_items", "child_epoch", "INTEGER NOT NULL DEFAULT 0 CHECK(child_epoch >= 0)"],
  ["obj_comments", "kind", "TEXT NOT NULL DEFAULT 'comment'"],
  ["obj_comments", "error", "TEXT"],
  ["obj_chats", "endpoint_id", "TEXT"],
  ["obj_chats", "launch_hash", "TEXT NOT NULL DEFAULT ''"],
  ["obj_relations", "removed_at", "INTEGER"],
  ["obj_links", "removed_at", "INTEGER"],
  ["obj_idem", "spaces", "TEXT"],
  ["obj_idem", "op_id", "TEXT"],
  ["obj_idem", "send_state", "TEXT"],
]

function fenceWriters(sql: Sql, sqliteReviewGuards = false): void {
  // The empty space id marks a home that must retain contributor history even with all gates off.
  sql.all("INSERT OR IGNORE INTO obj_review_policy (space, generation) VALUES ('', 1)")
  if (!sqliteReviewGuards) return

  const required = `EXISTS (SELECT 1 FROM obj_spaces WHERE id = NEW.space
    AND CASE WHEN json_valid(settings) THEN json_extract(settings, '$.review.mode') END = 'required')`
  const refuse = "BEGIN SELECT RAISE(ABORT, 'review required: this store needs an engine with review support'); END"
  const guard = (name: string, body: string) => {
    const statement = `CREATE TRIGGER ${name} ${body} ${refuse}`
    const old = one<{ sql: string }>(sql, "SELECT sql FROM sqlite_master WHERE type = 'trigger' AND name = ?", name)
    if (old?.sql === statement) return
    if (old) sql.all(`DROP TRIGGER ${name}`)
    sql.all(statement)
  }
  guard(
    "obj_review_guard_v1_settings",
    `BEFORE UPDATE OF settings ON obj_spaces
    WHEN CASE WHEN json_valid(OLD.settings) THEN json_extract(OLD.settings, '$.review.mode') END = 'required'
      AND CASE WHEN json_valid(NEW.settings) THEN json_type(NEW.settings, '$.review') END IS NOT 'object'`,
  )
  guard(
    "obj_review_guard_v1_done",
    `BEFORE UPDATE OF state_cat ON obj_items
    WHEN NEW.state_cat = 'completed' AND OLD.state_cat <> 'completed' AND ${required}
      AND (OLD.state_cat = 'canceled' OR NEW.archived_at IS NOT NULL
        OR NOT EXISTS (SELECT 1 FROM obj_reviews WHERE item = NEW.id AND state = 'approved'
          AND (used_version IS NULL OR used_version = NEW.version)))`,
  )
  guard(
    "obj_review_guard_v1_insert",
    `BEFORE INSERT ON obj_items
    WHEN NEW.state_cat = 'completed' AND ${required}`,
  )
}

/** creates the objectives tables, adds columns an older store lacks, then the indexes */
export function migrateObjectives(sql: Sql, sqliteReviewGuards = false): void {
  for (const statement of OBJ_SCHEMA) if (statement.startsWith("CREATE TABLE")) sql.all(statement)
  for (const [table, column, type] of OBJ_COLUMNS) {
    const columns = sql.all<{ name: string }>(`PRAGMA table_info(${table})`).map((c) => c.name)
    if (!columns.includes(column)) sql.all(`ALTER TABLE ${table} ADD COLUMN ${column} ${type}`)
  }
  for (const statement of OBJ_SCHEMA) if (!statement.startsWith("CREATE TABLE")) sql.all(statement)
  if (one(sql, "SELECT 1 FROM obj_review_policy WHERE space = '' OR generation > 0 LIMIT 1")) fenceWriters(sql, sqliteReviewGuards)
}

export const OBJ_METHODS = new Set([
  "obj_spaces",
  "obj_space_create",
  "obj_space_update",
  "obj_space_member",
  "obj_create",
  "obj_update",
  "obj_get",
  "obj_reviews",
  "obj_items",
  "obj_review_request",
  "obj_review_decide",
  "obj_claim",
  "obj_release",
  "obj_put",
  "obj_rm",
  "obj_records",
  "obj_subscribe",
  "obj_events",
  "obj_inbox",
  "obj_inbox_mark",
  "obj_batch",
  "obj_context",
  "obj_ask",
  "obj_wake",
  "obj_chat_start",
  "obj_chat_send",
  "obj_chat_messages",
  "obj_chat_end",
  "obj_chats",
  "obj_chat_state",
  "obj_chat_reply",
  "obj_grant_map",
  "obj_ask_sent",
  "obj_answered",
  "obj_chat_unsend",
  "obj_chat_sent",
  "obj_idem_store",
  "obj_chat_failed",
])

export const OBJ_MUTATING: ReadonlySet<string> = new Set([
  "obj_ask",
  "obj_wake",
  "obj_chat_start",
  "obj_chat_send",
  "obj_chat_end",
  "obj_chat_state",
  "obj_chat_reply",
  "obj_space_create",
  "obj_space_update",
  "obj_space_member",
  "obj_create",
  "obj_update",
  "obj_review_request",
  "obj_review_decide",
  "obj_claim",
  "obj_release",
  "obj_put",
  "obj_rm",
  "obj_subscribe",
  "obj_inbox_mark",
  "obj_batch",
  "obj_grant_map",
  "obj_ask_sent",
  "obj_answered",
  "obj_chat_unsend",
  "obj_chat_sent",
  "obj_idem_store",
  "obj_chat_failed",
])

export const SPACE_SLUG = /^[a-z0-9][a-z0-9-]{0,31}$/
export const SPACE_KEY = /^[A-Z][A-Z0-9]{0,9}$/
const SYSTEM = /^[a-z0-9-]{1,32}$/
const EXTERNAL_MAX = 16
const EXT_ID_CHARS = 256
const EXT_FIELDS = new Set(["id", "url", "synced_version", "synced_at"])
const EXTERNAL_KINDS = new Set<string>(["state", "label", "cycle", "milestone", "template", "comment", "relation", "link", "update"])
const MIRROR_KEYS = new Set(["enabled", "direction", "owns"])
const MIRROR_FIELDS = new Set([
  "title",
  "body",
  "state",
  "status",
  "priority",
  "estimate",
  "due",
  "start_on",
  "target_on",
  "labels",
  "owner",
  "agent",
  "parent",
  "cycle",
  "milestone",
  "members",
  "initiatives",
  "archived",
  "label",
  "template",
  "comment",
  "relation",
  "link",
  "update",
])
const PROJECT_SLUG = /^[a-z0-9][a-z0-9-]{0,47}$/
const SHORT_ID = /^([A-Z][A-Z0-9]{0,9})-(\d{1,9})$/
/** where a record id's prefix stores it, for {@link Objectives.hasRef} */
const RECORD_TABLES = [
  ["cmt_", "obj_comments"],
  ["rel_", "obj_relations"],
  ["lnk_", "obj_links"],
  ...["lbl_", "cyc_", "ms_", "viw_", "tpl_", "upd_"].map((prefix) => [prefix, "obj_records"] as const),
] as const

const RESERVED_SLUGS = new Set(["local", "me", "relay", "inbox", "views", "all"])
const COLOR = /^#[0-9a-fA-F]{6}$/
const TIMEZONES = new Set<string>()
const IDEMPOTENCY_MS = LIMITS.idempotencyS * 1000

type GrantAnswer = { mapping: null } | { endpoint: string; mapping: { item: string; short_id: string; address: string } }
interface GrantInputs {
  from: string
  from_holder?: string
  child: string
  child_holder?: string
  objective: { item?: string; kind?: "issue" | "project"; brief?: string }
  title: string
  granter_item?: string
}
const PUBLISH_REFUSALS_MAX = 5
const TITLE_CHARS = 256
const BODY_BYTES = 65_536
const DONE = new Set<ObjCategory>(["completed", "canceled"])
const CATEGORIES: readonly ObjCategory[] = ["triage", "backlog", "unstarted", "started", "completed", "canceled"]
const STATUSES: readonly ObjStatus[] = ["backlog", "planned", "in_progress", "paused", "completed", "canceled"]
const STATUS_CAT: Record<ObjStatus, ObjCategory> = {
  backlog: "backlog",
  planned: "unstarted",
  in_progress: "started",
  paused: "unstarted",
  completed: "completed",
  canceled: "canceled",
}
const ROLE_RANK: Record<ObjRole, number> = { guest: 1, member: 2, admin: 3 }
const LOUD = new Set<ObjEventType>(["assigned", "state", "commented", "related", "posted"])
const REASON_RANK: ObjReason[] = ["assigned", "mention", "review", "owner", "agent", "ancestor", "subscribed", "due"]
const INCLUDES = new Set(["children", "comments", "relations", "links", "updates", "events"])
const LINK_KINDS = new Set(["pr", "commit", "release", "artifact", "doc", "attachment", "other"])
const RELATION_TYPES = new Set(["blocks", "related", "duplicate"])
const RECORD_TYPES = new Set<ObjRecordType>(["state", "label", "cycle", "milestone", "view", "template", "comment", "relation", "link", "update"])
const GROUPS = new Set(["state", "priority", "owner", "agent", "project", "cycle", "label", "milestone", "none"])
/** a subtree larger than this is filtered while scanning the sort's index, not read whole by path and sorted */
const UNDER_INDEXED = 2000
/** the linked projects an initiative's view lists; the rest are counted in its rollup */
const INITIATIVE_PROJECTS_SHOWN = 1000
/** rows a bulk change reads or writes per statement */
const RELEASE_PAGE = 200
/** what a guest may set on the issue it files */
const GUEST_FIELDS = new Set(["kind", "space", "parent", "title", "body", "priority", "labels", "estimate", "due", "subscribe", "client_id"])
/** methods a batch refuses: a batch never sends a message the host must carry */
const NOT_BATCHED = new Set([
  "obj_batch",
  "obj_ask",
  "obj_chat_send",
  "obj_chat_state",
  "obj_chat_reply",
  "obj_grant_map",
  "obj_ask_sent",
  "obj_answered",
  "obj_chat_unsend",
  "obj_chat_sent",
  "obj_idem_store",
  "obj_chat_failed",
])
const WAKE_DEBOUNCE_MS = 60_000
/** what a chat seed as of an earlier event cannot know: counts, rollups and flags derived from the item's present */
const AS_OF_DERIVED = [
  "excerpt",
  "health_stale",
  "overdue",
  "rollup",
  "subscribers",
  "subscribed",
  "blocked",
  "relations_count",
  "comments_count",
  "links_count",
  "updated_at",
  "version",
  "decision_reason",
  "hidden_projects",
  "projects_truncated",
  "health_at",
  "started_at",
  "completed_at",
  "canceled_at",
  "archived_at",
  "last_agent",
]
const WAKES_PER_HOUR = 20
const WAKES_PER_CALLER_HOUR = 60
const CHAT_IDLE_MS = 6 * 3_600_000
/** harnesses whose sessions fork natively (`--resume <id> --fork-session`); a `claude-*` label counts as claude */
const FORK_HARNESSES = ["claude"]
const COMMENT_KINDS = new Set(["comment", "question", "handback", "decision"])
const BUILTIN_VIEWS = new Set(["my", "my_agents", "decisions"])

export const DEFAULT_STATES: readonly ObjState[] = [
  { id: "triage", name: "Triage", category: "triage", color: "#fc7840", position: 0, needs_human: true },
  { id: "backlog", name: "Backlog", category: "backlog", color: "#bec2c8", position: 1, needs_human: false },
  { id: "todo", name: "Todo", category: "unstarted", color: "#e2e2e2", position: 2, needs_human: false },
  { id: "in_progress", name: "In Progress", category: "started", color: "#f2c94c", position: 3, needs_human: false },
  { id: "in_review", name: "In Review", category: "started", color: "#0f783c", position: 4, needs_human: true },
  { id: "blocked", name: "Blocked", category: "started", color: "#eb5757", position: 5, needs_human: true },
  { id: "done", name: "Done", category: "completed", color: "#5e6ad2", position: 6, needs_human: false },
  { id: "canceled", name: "Canceled", category: "canceled", color: "#95a2b3", position: 7, needs_human: false },
]

const DEFAULT_SETTINGS: ObjSpaceSettings = {
  agents_edit: "own",
  notify_ancestors: true,
  update_stale_days: 14,
  default_state: "backlog",
  triage_state: "triage",
  repo: null,
  fleet: true,
  chat_retention_days: 30,
  pr_source: null,
  mirrors: {},
}

interface SpaceRow {
  id: string
  slug: string
  key: string
  name: string
  description: string
  access: ObjAccess
  timezone: string
  cycles: string | null
  settings: string
  states: string
  next_number: number
  seq: number
  checked_on: string | null
  created_at: number
  created_by: string
  archived_at: number | null
}

interface ItemRow {
  id: string
  space: string
  number: number
  kind: ObjKind
  slug: string | null
  title: string
  body: string
  state: string | null
  status: ObjStatus | null
  state_cat: ObjCategory
  priority: number
  prio_rank: number
  estimate: number | null
  due: string | null
  start_on: string | null
  target_on: string | null
  owner: string | null
  agent: string | null
  creator: string
  parent: string | null
  project: string | null
  path: string
  depth: number
  cycle: string | null
  milestone: string | null
  members: string | null
  rank: string
  ext_key: string | null
  last_agent: string | null
  health: ObjHealth | null
  health_at: number | null
  r_issues: number
  r_completed: number
  r_started: number
  r_canceled: number
  p_total: number
  p_completed: number
  p_started: number
  p_canceled: number
  created_at: number
  updated_at: number
  started_at: number | null
  completed_at: number | null
  canceled_at: number | null
  archived_at: number | null
  version: number
  review_contributors: string
  child_epoch: number
}

interface ReviewRow extends Omit<ObjReview, "requested_at" | "dismissed_at" | "decided_at"> {
  space: string
  reviewer_controller: string
  requested_at: number
  dismissed_at: number | null
  decided_at: number | null
}

function reviewView(row: ReviewRow): ObjReview {
  const { space: _space, reviewer_controller: _controller, ...round } = row
  return { ...round, requested_at: iso(row.requested_at)!, decided_at: iso(row.decided_at), dismissed_at: iso(row.dismissed_at) }
}

function outstanding(row: ReviewRow | undefined): row is ReviewRow {
  return !!row && row.used_version === null && (row.state === "requested" || row.state === "approved")
}

function staleReview(): never {
  throw new RelayError("scope_refused", "Refresh the review before retrying", undefined, { reason: "review_stale" })
}

const reviewRefusals = {
  contributor: "A contributor to this item could not be identified, so it cannot be approved. Open a new item for this work.",
  requester: "The requester could not be identified, so this request cannot be made.",
  reviewer: "Reviewer is ineligible",
}

function ineligible(cause: keyof typeof reviewRefusals = "reviewer"): never {
  throw new RelayError("scope_refused", reviewRefusals[cause], undefined, { reason: "review_ineligible" })
}

interface RecordRow {
  id: string
  space: string | null
  item: string | null
  type: ObjRecordType
  position: number
  data: string
  created_by: string
  created_at: number
  updated_at: number
  archived_at: number | null
}

type Counters = [number, number, number, number, number, number, number, number]
const ZERO: Counters = [0, 0, 0, 0, 0, 0, 0, 0]

type Params = Record<string, unknown>
type ReviewPage = {
  generation: number
  members: Map<string, { role: ObjRole; tree: number }>
  candidates: Map<string, ReturnType<typeof reviewCandidate>>
}
type Space = SpaceRow & { st: ObjState[]; set: ObjSpaceSettings; cyc: ObjCycleSettings | null; reviewPage?: ReviewPage }
export interface ObjEndpointState {
  presence: "online" | "idle" | "offline" | "hibernated"
  status: { state: string; note: string } | null
  status_at: string | null
  revivable: boolean
  wake: string | null
  waking: boolean
  declined: string | null
  retired: boolean
  /** offline past `LIMITS.handleBoundS` with no way to wake it */
  stale: boolean
  title: string | null
  machine: string | null
  harness: string | null
  session: string | null
  transcript: string | null
  cwd: string | null
  /** Private bridge state. Absence keeps legacy session inference. */
  chatSource?: { unknown: true } | null | { rev: string; harness: string; modes: readonly ("fork" | "seeded")[] }
  chatSourceLink?: string
}

interface ChatRow {
  id: string
  space: string
  item: string
  started_by: string
  harness: string | null
  mode: string
  machine: string | null
  source: string
  endpoint: string
  endpoint_id: string | null
  launch_hash: string
  state: string
  reason: string | null
  at_seq: number
  created_at: number
  last_at: number
  ended_at: number | null
  purged_at: number | null
}

interface Ctx {
  signal?: { item: string } | undefined
  chats?: Parameters<ObjHost["startChat"]>[0][]
  chatsEnded?: Parameters<ObjHost["endChat"]>[0][]
  chatMessages?: Parameters<ObjHost["chatMessage"]>[0][]
  caller: ObjCaller
  /** inside a write's transaction: cycle upkeep runs in it instead of its own */
  inTx?: boolean
  /** the spaces this call resolved a reference in, which a repeat of its client_id must still see */
  touched?: Set<string> | undefined
  /** events written in this call, emitted after it commits */
  events: { space: string; seq: number; event: ObjEvent; item: string | null }[]
  deliveries: (Parameters<ObjHost["deliver"]>[0] | (() => boolean))[]
  wakeResults?: Map<string, unknown>
  /** where the current mutation's messages start in `deliveries`: a wake it triggers withholds only those */
  deliveryMark?: number
}

function equalJson(a: unknown, b: unknown): boolean {
  if (a === b) return true
  if (Array.isArray(a)) return Array.isArray(b) && a.length === b.length && a.every((v, i) => equalJson(v, b[i]))
  return isObj(a) && isObj(b) && Object.keys(a).length === Object.keys(b).length && Object.keys(a).every((k) => Object.hasOwn(b, k) && equalJson(a[k], b[k]))
}

function randomToken(): string {
  const bytes = new Uint8Array(32)
  crypto.getRandomValues(bytes)
  return Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")
}

let lastIdMs = 0
let idSeq = 0

/** an id sortable by creation, also within one millisecond: the time, a per-millisecond counter, then random hex */
function newId(prefix: string, now: number): string {
  idSeq = now === lastIdMs ? idSeq + 1 : 0
  lastIdMs = now
  const bytes = new Uint8Array(6)
  crypto.getRandomValues(bytes)
  return `${prefix}_${now.toString(36).padStart(9, "0")}${(idSeq & 0xffff).toString(16).padStart(4, "0")}${Array.from(bytes, (b) => b.toString(16).padStart(2, "0")).join("")}`
}

const iso = (ms: number | null): string | null => (ms === null ? null : new Date(ms).toISOString())
/** stored JSON; text that does not parse is a storage failure, never an empty value */
const json = <T>(text: string | null, fallback: T): T => {
  if (!text) return fallback
  try {
    return JSON.parse(text) as T
  } catch {
    throw new RelayError("unavailable", "the objectives store failed")
  }
}
const bytes = (s: string): number => new TextEncoder().encode(s).length
const isObj = (v: unknown): v is Params => typeof v === "object" && v !== null && !Array.isArray(v)

/**
 * a record of the item, by its alias `t`, written at or before the anchor event and not changed after it: the events that wrote it
 * carry its id; binds the anchor seq twice
 */
const recordedBy = (t: string): string =>
  `EXISTS (SELECT 1 FROM obj_events e WHERE e.item = ${t}.item AND e.seq <= ? AND length(replace(e.record, '"id":"' || ${t}.id || '"', '')) < length(e.record)) AND NOT EXISTS (SELECT 1 FROM obj_events e WHERE e.item = ${t}.item AND e.seq > ? AND length(replace(e.record, '"id":"' || ${t}.id || '"', '')) < length(e.record))`

/** a principal as a seed of an earlier time shows it: without its live presence, harness or status */
const pastPrincipal = (p: ObjPrincipalView | undefined): ObjPrincipalView | undefined => {
  if (!p) return p
  const { presence: _p, harness: _h, status: _s, ...rest } = p
  return rest
}

function str(v: unknown, field: string, max: number, opts: { empty?: boolean } = {}): string {
  if (typeof v !== "string") throw new RelayError("invalid_params", `${field} is a string`)
  const t = v.trim()
  if (!t && !opts.empty) throw new RelayError("invalid_params", `${field} is empty`)
  if (t.length > max) throw new RelayError("too_large", `${field} is at most ${max} characters`)
  return t
}

function text(v: unknown, field: string): string {
  if (typeof v !== "string") throw new RelayError("invalid_params", `${field} is a string`)
  if (bytes(v) > BODY_BYTES) throw new RelayError("too_large", `${field} is at most ${BODY_BYTES} bytes`)
  return v
}

function validTimezone(tz: unknown): string {
  if (typeof tz !== "string") throw new RelayError("invalid_params", "timezone is an IANA name")
  if (TIMEZONES.has(tz)) return tz
  try {
    new Intl.DateTimeFormat("en-US", { timeZone: tz })
  } catch {
    throw new RelayError("invalid_params", `${tz} is not a time zone`)
  }
  TIMEZONES.add(tz)
  return tz
}

function contribution(row: Pick<ItemRow, "kind" | "archived_at" | "state_cat" | "estimate">): Counters {
  if (row.kind !== "issue" || row.archived_at !== null) return ZERO
  const w = row.estimate ?? 1
  const c = row.state_cat
  return [
    1,
    c === "completed" ? 1 : 0,
    c === "started" ? 1 : 0,
    c === "canceled" ? 1 : 0,
    w,
    c === "completed" ? w : 0,
    c === "started" ? w : 0,
    c === "canceled" ? w : 0,
  ]
}

const countersOf = (r: ItemRow): Counters => [r.r_issues, r.r_completed, r.r_started, r.r_canceled, r.p_total, r.p_completed, r.p_started, r.p_canceled]
const add = (a: Counters, b: Counters, sign = 1): Counters => a.map((x, i) => x + sign * b[i]!) as Counters

function rollupOf(c: Counters): ObjRollup {
  const denom = c[4] - c[7]
  return {
    issues: c[0],
    completed: c[1],
    started: c[2],
    canceled: c[3],
    points: c[4],
    points_completed: c[5],
    points_started: c[6],
    points_canceled: c[7],
    progress: denom > 0 ? c[5] / denom : 0,
  }
}

const pathIds = (path: string): string[] => path.split("/").filter(Boolean)

/** a timestamp parameter: RFC 3339 with an offset, never a relative form */
function instant(value: unknown): number {
  const t = typeof value === "string" ? timestampMs(value) : Number.NaN
  if (Number.isNaN(t)) throw new RelayError("invalid_params", `${String(value)} is not a time: RFC 3339 with an offset`)
  return t
}

/** the objectives engine of one home: a broker's local spaces or a hub's org spaces */
export class Objectives {
  readonly limits: ObjLimits
  private readonly outbox: { run: () => void; refusals: number }[] = []
  private draining = false
  private reconciledRevision?: number
  private reviewRequired = false
  private transferringSession = false

  constructor(
    private readonly sql: Sql,
    private readonly tx: <T>(fn: () => T) => T,
    private readonly host: ObjHost,
    limits: Partial<ObjLimits> = {},
  ) {
    this.limits = { ...OBJ_LIMITS, ...limits }
  }

  migrate(): void {
    this.tx(() => migrateObjectives(this.sql, this.host.sqliteReviewGuards ?? this.host.localSqlite))
  }

  /** runs one `obj_*` method for `caller` */
  call(caller: ObjCaller, method: string, params: Params): unknown {
    return this.run(caller, method, params, false)
  }

  /** Only the authenticated HTTP binding selects these methods and supplies the expected home. */
  providerCall(home: string, caller: ObjCaller, method: string, p: Params): unknown {
    if (!isObj(p) || p.home !== home || !/^h_[0-9a-f]{32}$/.test(home)) throw new RelayError("unauthorized", "wrong provider home")
    if (!wellFormed(p)) throw new RelayError("invalid_params", "invalid provider parameters")
    const only = (...names: string[]) => Object.keys(p).every((k) => k === "home" || names.includes(k))
    if (method === "provider_send") {
      if (caller.principal === "system") throw new RelayError("unauthorized", "a send requires its caller")
      if (
        !only("method", "params") ||
        (p.method !== "obj_ask" && p.method !== "obj_chat_send") ||
        !isObj(p.params) ||
        typeof p.params.client_id !== "string" ||
        "home" in p.params ||
        "wait_s" in p.params
      )
        throw new RelayError("invalid_params", "expected a keyed ask or chat send")
      return this.run(caller, p.method, p.params, true)
    }
    if (caller.principal !== "system" || !caller.steward || caller.readOnly)
      throw new RelayError("unauthorized", "only the host may finish a send or map a grant")
    if (method === "provider_idem_store") {
      if (
        !only("caller", "key", "expected_op", "result") ||
        typeof p.caller !== "string" ||
        !p.caller ||
        typeof p.key !== "string" ||
        !p.key ||
        p.key.length > 128 ||
        typeof p.expected_op !== "string" ||
        !/^s_[0-9a-f]{32}$/.test(p.expected_op) ||
        (p.result !== null && !finalSend(p.result))
      )
        throw new RelayError("invalid_params", "invalid send finish")
      return this.finishSend(p.caller, p.key, p.expected_op, p.result)
    }
    if (method === "provider_grant_map") {
      const o = p.objective
      const granter = typeof p.granter === "string" ? this.host.principal(p.granter) : null
      if (
        !only("op_id", "granter", "endpoint", "objective", "title", "granter_item") ||
        !granter ||
        granter.kind === "system" ||
        typeof p.endpoint !== "string" ||
        this.host.principal(p.endpoint)?.kind !== "agent" ||
        typeof p.op_id !== "string" ||
        typeof p.title !== "string" ||
        !isObj(o) ||
        Object.keys(o).some((k) => !["item", "kind", "brief"].includes(k)) ||
        (o.item === undefined && o.kind === undefined) ||
        (o.item !== undefined && (typeof o.item !== "string" || !o.item.trim() || o.item.length > 512)) ||
        (o.kind !== undefined && o.kind !== "issue" && o.kind !== "project") ||
        (o.brief !== undefined && (typeof o.brief !== "string" || bytes(o.brief) > BODY_BYTES)) ||
        (p.granter_item !== undefined && (typeof p.granter_item !== "string" || !p.granter_item || o.item !== undefined))
      )
        throw new RelayError("invalid_params", "invalid grant mapping")
      const { mapping } = this.mapGrantReceipt(
        `provider:${home}`,
        p.op_id,
        {
          principal: granter.id,
          kind: granter.kind,
          steward: granter.kind !== "agent" && this.host.steward(granter.id),
        },
        { from: granter.id, child: p.endpoint, objective: o, title: p.title, ...(p.granter_item ? { granter_item: p.granter_item } : {}) },
      )
      return { mapping }
    }
    throw new RelayError("method_not_found", "unknown provider operation")
  }

  private run(caller: ObjCaller, method: string, params: Params, providerSend: boolean): unknown {
    if (!this.reviewsEnabled && method.startsWith("obj_review")) throw new RelayError("method_not_found", `unknown method ${method}`)
    if (!OBJ_METHODS.has(method)) throw new RelayError("method_not_found", `unknown method ${method}`)
    if (!isObj(params)) throw new RelayError("invalid_params", "params is an object")
    if (!wellFormed(params)) throw new RelayError("invalid_params", "a string holds U+0000 or an unpaired surrogate")
    if (OBJ_MUTATING.has(method) && caller.readOnly) throw new RelayError("unauthorized", "this session only reads objectives")
    if (this.reviewsEnabled) this.reconcileHost()
    const revision = this.reconciledRevision
    const ctx: Ctx = { caller, events: [], deliveries: [] }
    if (!OBJ_MUTATING.has(method)) {
      try {
        return this.dispatch(ctx, method, params)
      } finally {
        this.emit(ctx)
      }
    }
    ctx.inTx = true
    const result = this.tx(() => {
      this.checkWriter()
      const out = this.idempotent(ctx, method, params, providerSend)
      this.deliver(ctx)
      if (revision !== undefined) this.checkIdentityRevision(revision)
      return out
    })
    this.emit(ctx)
    return result
  }

  /** a mutating method under its caller's `client_id`: a repeat within a day answers the first result */
  private idempotent(ctx: Ctx, method: string, params: Params, providerSend: boolean, onReplay?: () => void): unknown {
    const clientId = params.client_id
    if (clientId === undefined) return this.dispatch(ctx, method, params)
    if (typeof clientId !== "string" || !clientId || clientId.length > 128) throw new RelayError("invalid_params", "client_id is 1 to 128 characters")
    const { client_id: _, ...rest } = params
    const hash = this.host.hash(JSON.stringify([method, rest]))
    const now = this.host.now()
    const seen = one<{ payload_hash: string; result: string; created_at: number; spaces: string | null; op_id: string | null; send_state: string | null }>(
      this.sql,
      `SELECT payload_hash, result, created_at, spaces, op_id, send_state FROM obj_idem WHERE caller = ? AND client_id = ?`,
      ctx.caller.principal,
      clientId,
    )
    if (seen && seen.created_at > now - IDEMPOTENCY_MS) {
      const launcher = method === "obj_chat_reply" || method === "obj_chat_state"
      const checked = ctx.caller.principal !== "system" && !launcher
      const spaces = idemSpaces(seen.spaces)
      if (!spaces && checked) throw new RelayError("not_found", "no such item or space")
      if (seen.payload_hash !== hash) throw new RelayError("invalid_params", `client_id ${clientId} was already used for a different call`)
      for (const space of spaces ?? []) ctx.touched?.add(space)
      if (checked && (spaces ?? []).some((space) => !this.sees(ctx.caller, space))) throw new RelayError("not_found", "no such item or space")
      onReplay?.()
      const cached = ctx.wakeResults?.get(clientId) ?? (JSON.parse(seen.result) as unknown)
      if (ctx.caller.principal !== "system") this.readerReplay(ctx.caller, cached)
      if (checked) for (const chat of new Set([...namedIds(rest, "chat"), ...namedIds(cached, "chat")])) this.chatRow(ctx, chat, true)
      const result = method === "obj_ask" || method === "obj_chat_send" ? { ...(cached as Params), duplicate: true } : cached
      return providerSend ? { op_id: seen.op_id, state: seen.send_state ?? "legacy", expires_at: iso(seen.created_at + IDEMPOTENCY_MS), result } : result
    }
    const eventsMark = ctx.events.length
    const deliveryMark = ctx.deliveries.length
    const outer = ctx.touched
    ctx.touched = new Set()
    let result: unknown
    try {
      result = this.dispatch(ctx, method, rest)
    } finally {
      for (const space of ctx.touched) outer?.add(space)
    }
    const spaces = new Set([...ctx.touched, ...ctx.events.slice(eventsMark).map((e) => e.space)])
    for (const space of this.namedSpaces(ctx, rest)) spaces.add(space)
    for (const space of this.spacesNamed(result, ctx.caller)) spaces.add(space)
    for (const space of spaces) outer?.add(space)
    ctx.touched = outer
    if (ctx.deliveries.slice(deliveryMark).some((d) => typeof d === "function")) {
      ctx.wakeResults ??= new Map()
      ctx.wakeResults.set(clientId, result)
    }
    const op = providerSend ? `s_${randomToken().slice(0, 32)}` : null
    this.sql.all(
      `INSERT OR REPLACE INTO obj_idem (caller, client_id, payload_hash, result, created_at, spaces, op_id, send_state) VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
      ctx.caller.principal,
      clientId,
      hash,
      JSON.stringify(result),
      now,
      idemSpacesText([...spaces]),
      op,
      op ? "planned" : null,
    )
    return providerSend ? { op_id: op, expires_at: iso(now + IDEMPOTENCY_MS), state: "planned", result } : result
  }

  /** the spaces of every item, space, chat, comment, relation, link, notification and record a value names by id: what a cached result depends on */
  private spacesNamed(value: unknown, reader?: ObjCaller): Set<string> {
    const out = new Set<string>()
    const items = new Set(namedIds(value, "obj"))
    if (reader)
      for (const id of items)
        for (const { space } of this.sql.all<{ space: string }>(
          `SELECT DISTINCT p.space AS space FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project WHERE ip.initiative = ? ORDER BY p.space`,
          id,
        ))
          if (this.sees(reader, space)) out.add(space)
    for (const id of namedIds(value, "spc")) if (this.spaceById(id)) out.add(id)
    for (const [prefix, table] of [
      ["chat", "obj_chats"],
      ["cmt", "obj_comments"],
      ["lnk", "obj_links"],
      ["ntf", "obj_notifs"],
    ] as const)
      for (const id of namedIds(value, prefix)) {
        const row = one<{ space: string | null }>(this.sql, `SELECT space FROM ${table} WHERE id = ?`, id)
        if (row?.space) out.add(row.space)
      }
    for (const id of namedIds(value, "rel")) {
      const row = one<{ src: string; dst: string }>(this.sql, `SELECT src, dst FROM obj_relations WHERE id = ?`, id)
      if (row && reader) for (const end of [row.src, row.dst]) if (this.readable(reader, end)) items.add(end)
    }
    for (const prefix of ["lbl", "cyc", "ms", "viw", "tpl", "upd", "rec"])
      for (const id of namedIds(value, prefix)) {
        const row = one<{ space: string | null; item: string | null }>(this.sql, `SELECT space, item FROM obj_records WHERE id = ?`, id)
        if (row?.space) out.add(row.space)
        if (row?.item) items.add(row.item)
      }
    for (const id of items) {
      const row = this.itemRow(id)
      if (row) out.add(row.space)
    }
    return out
  }

  /** a cached result as its caller may read it now: a space view keeps its roster only for a current admin, and every saved view it names must still be the caller's or shared */
  private readerReplay(caller: ObjCaller, cached: unknown): void {
    for (const id of new Set(namedIds(cached, "viw"))) {
      const row = one<{ space: string | null; data: string }>(this.sql, `SELECT space, data FROM obj_records WHERE id = ?`, id)
      if (!row) continue
      const d = json<{ owner?: unknown; shared?: unknown }>(row.data, {})
      if (d.owner !== caller.principal && !(d.shared === true && row.space !== null)) throw new RelayError("not_found", "no such item or space")
    }
    const walk = (v: unknown): void => {
      if (Array.isArray(v)) v.forEach(walk)
      else if (isObj(v)) {
        if ("members" in v && typeof v.id === "string" && /^spc_[0-9a-z]{25}$/.test(v.id)) {
          const space = this.spaceById(v.id)
          if (!space || this.roleOf(caller, space) !== "admin") delete v.members
        }
        for (const [k, x] of Object.entries(v)) if (!FREE_TEXT.has(k) && !(k === "comment" && "request_seq" in v)) walk(x)
      }
    }
    walk(cached)
  }

  /** the spaces a call's own references name: its space, item, parent and chat */
  private namedSpaces(ctx: Ctx, p: Params): string[] {
    const out: string[] = []
    const tryAdd = (fn: () => string | undefined) => {
      try {
        const id = fn()
        if (id) out.push(id)
      } catch (error) {
        if (!(error instanceof RelayError)) throw error
      }
    }
    if (typeof p.topic === "string") return out
    if (p.space !== undefined && p.space !== null) tryAdd(() => this.space(ctx, p.space).space.id)
    for (const key of ["item", "parent"] as const) if (typeof p[key] === "string") tryAdd(() => this.item(ctx, p[key]).space.id)
    if (typeof p.chat === "string") {
      const chat = p.chat
      tryAdd(() => one<{ space: string }>(this.sql, `SELECT space FROM obj_chats WHERE id = ?`, chat)?.space)
    }
    return out
  }

  /** the messages of a change, written in its transaction */
  private deliver(ctx: Ctx): void {
    let skipped = false
    for (const d of ctx.deliveries.splice(0))
      try {
        if (typeof d === "function") {
          if (!d()) skipped = true
        } else if (d.obj.type === "updated") {
          const space = this.spaceById(this.itemRow(d.obj.item)!.space)!
          d.to = d.to.filter((id) => this.principalRole(id, space))
          if (d.to.length) reviewDispatch(() => this.host.deliver(d))
        } else this.host.deliver(d)
      } catch (error) {
        throw new RelayError("unavailable", `the host could not enlist a message: ${error instanceof Error ? error.message : String(error)}`, 1)
      }
    if (skipped)
      for (const [clientId, result] of ctx.wakeResults ?? [])
        this.sql.all("UPDATE obj_idem SET result = ? WHERE caller = ? AND client_id = ?", JSON.stringify(result), ctx.caller.principal, clientId)
  }

  /** a committed change's events, for live watchers; each watcher renders the item as it may see it */
  private emit(ctx: Ctx): void {
    for (const e of ctx.events.splice(0)) this.enqueue(() => this.host.emit({ space: e.space, seq: e.seq, event: e.event, item: e.item }))
    for (const c of ctx.chats?.splice(0) ?? []) this.enqueue(() => this.host.startChat(c))
    for (const c of ctx.chatsEnded?.splice(0) ?? []) this.enqueue(() => this.host.endChat(c))
    for (const m of ctx.chatMessages?.splice(0) ?? []) this.enqueue(() => this.host.chatMessage(m))
    this.flush()
  }

  private enqueue(run: () => void): void {
    this.outbox.push({ run, refusals: 0 })
  }

  private publish(run: () => void): void {
    this.enqueue(run)
    this.flush()
  }

  /**
   * publishes committed callbacks in commit order; one the host refuses stays at the head and holds back the rest until the next flush,
   * and is dropped after five refusals running
   */
  flush(): void {
    if (this.draining) return
    this.draining = true
    try {
      while (this.outbox.length) {
        const head = this.outbox[0]!
        try {
          head.run()
        } catch (error) {
          if (++head.refusals < PUBLISH_REFUSALS_MAX) return
          console.warn(`objectives: a host refused a publication callback ${PUBLISH_REFUSALS_MAX} times; it is dropped`, error)
        }
        this.outbox.shift()
      }
    } finally {
      this.draining = false
    }
  }

  /** an item as `caller` sees it without its body, or null when it cannot */
  itemFor(caller: ObjCaller, id: string): ObjItemView | null {
    const row = this.itemRow(id)
    if (!row) return null
    const space = this.spaceById(row.space)
    if (!space || !this.roleOf(caller, space)) return null
    return this.views([row], caller, { body: false })[0]!
  }

  private dispatch(ctx: Ctx, method: string, p: Params): unknown {
    if ("reviews" in p && (!this.reviewsEnabled || !["obj_get", "obj_items", "obj_spaces", "obj_context"].includes(method) || typeof p.reviews !== "boolean"))
      throw new RelayError("invalid_params", "reviews is an optional boolean on supported reads")
    switch (method) {
      case "obj_review_request":
      case "obj_review_decide":
      case "obj_reviews":
        if (!this.reviewsEnabled) throw new RelayError("method_not_found", `unknown method ${method}`)
        return this.reviewCall(ctx, method, p)
      case "obj_spaces":
        return this.spaces(ctx, p)
      case "obj_space_create":
        return this.spaceCreate(ctx, p)
      case "obj_space_update":
        return this.spaceUpdate(ctx, p)
      case "obj_space_member":
        return this.spaceMember(ctx, p)
      case "obj_create":
        return this.create(ctx, p)
      case "obj_update":
        return this.update(ctx, p)
      case "obj_get":
        return this.get(ctx, p)
      case "obj_items":
        return this.items(ctx, p)
      case "obj_claim":
        return this.claim(ctx, p)
      case "obj_release":
        return this.releaseCall(ctx, p)
      case "obj_put":
        return this.put(ctx, p)
      case "obj_rm":
        return this.rm(ctx, p)
      case "obj_records":
        return this.records(ctx, p)
      case "obj_subscribe":
        return this.subscribe(ctx, p)
      case "obj_events":
        return this.eventsList(ctx, p)
      case "obj_inbox":
        return this.inbox(ctx, p)
      case "obj_inbox_mark":
        return this.inboxMark(ctx, p)
      case "obj_batch":
        return this.batch(ctx, p)
      case "obj_context":
        return this.context(ctx, p)
      case "obj_ask":
        return this.ask(ctx, p)
      case "obj_wake":
        return this.wakeCall(ctx, p)
      case "obj_chat_start":
        return this.chatStart(ctx, p)
      case "obj_chat_send":
        return this.chatSend(ctx, p)
      case "obj_chat_messages":
        return this.chatMessages(ctx, p)
      case "obj_chat_end":
        return this.chatEnd(ctx, p)
      case "obj_chats":
        return this.chats(ctx, p)
      case "obj_chat_state":
      case "obj_chat_reply":
        return this.chatLauncher(ctx, method, p)
      case "obj_ask_sent":
      case "obj_answered":
      case "obj_chat_unsend":
      case "obj_chat_sent":
      case "obj_idem_store":
      case "obj_chat_failed": {
        if (ctx.caller.principal !== "system") throw new RelayError("unauthorized", `${method} is the host's`)
        if (method === "obj_idem_store") {
          if (typeof p.caller !== "string" || typeof p.key !== "string") throw new RelayError("invalid_params", "caller and key")
          this.idemStore(p.caller, p.key, p.result ?? null)
        } else if (method === "obj_ask_sent")
          this.askSent(
            String(p.comment),
            typeof p.message === "string"
              ? { message: p.message, to: typeof p.to === "string" ? p.to : undefined }
              : { error: String(p.error ?? "unavailable") },
          )
        else if (method === "obj_answered") return { stored: this.answered(String(p.message), String(p.from), String(p.body ?? "")) }
        else if (method === "obj_chat_unsend") this.chatUnsend(String(p.chat), Number(p.seq))
        else if (method === "obj_chat_sent") this.turnSent(String(p.chat), Number(p.seq), ctx)
        else this.chatFailed(String(p.chat), String(p.reason ?? "the launcher failed"), p.clean === true)
        return { ok: true }
      }
      case "obj_grant_map": {
        if (ctx.caller.principal !== "system") throw new RelayError("unauthorized", "obj_grant_map is the host's")
        const granter = typeof p.granter === "string" ? this.host.principal(p.granter) : null
        if (!granter || typeof p.endpoint !== "string" || !isObj(p.objective)) throw new RelayError("invalid_params", "granter, endpoint and objective")
        const caller: ObjCaller = {
          principal: granter.id,
          kind: granter.kind === "agent" ? "agent" : "human",
          steward: granter.kind !== "agent" && this.host.steward(granter.id),
        }
        const map: Ctx = { caller, events: [], deliveries: [], inTx: true, touched: ctx.touched }
        try {
          const endpoint = p.endpoint
          const result = this.tx(() =>
            this.mapInto(
              map,
              endpoint,
              p.objective as { item?: string; kind?: "issue" | "project"; brief?: string },
              String(p.title ?? "worker"),
              typeof p.granter_item === "string" ? p.granter_item : null,
            ),
          )
          ctx.events.push(...map.events)
          ctx.deliveries.push(...map.deliveries)
          if (map.chats?.length) {
            ctx.chats ??= []
            ctx.chats.push(...map.chats)
          }
          if (map.chatsEnded?.length) {
            ctx.chatsEnded ??= []
            ctx.chatsEnded.push(...map.chatsEnded)
          }
          return result
        } catch (error) {
          if (!(error instanceof RelayError) || error.code === "unavailable") throw error
          return null
        }
      }
    }
    throw new RelayError("method_not_found", `unknown method ${method}`)
  }

  // ---------------------------------------------------------------- spaces and roles

  private load(row: SpaceRow): Space {
    return {
      ...row,
      st: json<ObjState[]>(row.states, []),
      set: { ...DEFAULT_SETTINGS, ...json<Partial<ObjSpaceSettings>>(row.settings, {}) },
      cyc: json(row.cycles, null),
    }
  }

  private spaceById(id: string): Space | undefined {
    const row = one<SpaceRow>(this.sql, `SELECT * FROM obj_spaces WHERE id = ?`, id)
    return row ? this.load(row) : undefined
  }

  spaceAddress(s: Pick<SpaceRow, "slug">): string {
    return `${this.host.home()}/${s.slug}`
  }

  /** a space by id, address or slug, visible to the caller */
  private space(ctx: Ctx, ref: unknown): { space: Space; role: ObjRole } {
    if (typeof ref !== "string" || !ref.trim()) throw new RelayError("invalid_params", "space is an address like local/<space> or <org>/<space>")
    const text = ref.trim()
    let row: SpaceRow | undefined
    if (text.startsWith("spc_")) row = one<SpaceRow>(this.sql, `SELECT * FROM obj_spaces WHERE id = ?`, text)
    else {
      const parts = text.split("/")
      if (parts.length > 2 || (parts.length === 2 && !this.host.isHome(parts[0]!))) throw new RelayError("not_found", `no space ${text}`)
      row = one<SpaceRow>(this.sql, `SELECT * FROM obj_spaces WHERE slug = ?`, parts.at(-1)!)
    }
    const space = row ? this.load(row) : undefined
    const role = space ? this.roleOf(ctx.caller, space) : null
    if (!space || !role) throw new RelayError("not_found", `no space ${text}`)
    ctx.touched?.add(space.id)
    if (ctx.inTx && space.checked_on !== todayIn(space.timezone, this.host.now())) {
      this.maintain(ctx, space)
      return { space: this.spaceById(space.id)!, role }
    }
    return { space, role }
  }

  /** the caller's effective role in a space, null when it cannot see it */
  roleOf(caller: ObjCaller, space: Pick<Space, "id" | "access" | "reviewPage">): ObjRole | null {
    if (caller.steward) return "admin"
    let best: ObjRole | null = space.access === "org_write" ? "member" : space.access === "org_read" ? "guest" : null
    const bump = (r: ObjRole) => {
      if (!best || ROLE_RANK[r] > ROLE_RANK[best]) best = r
    }
    const members = space.reviewPage?.members
    const direct = members
      ? members.get(caller.principal)
      : one<{ role: ObjRole }>(this.sql, `SELECT role FROM obj_members WHERE space = ? AND principal = ?`, space.id, caller.principal)
    if (direct) bump(direct.role)
    if (caller.kind === "agent") {
      const above = this.host.ancestors(caller.principal)
      if (members) {
        for (const id of above) {
          const member = members.get(id)
          if (member?.tree) bump(member.role)
        }
      } else if (above.length) {
        for (const r of this.sql.all<{ role: ObjRole }>(
          `SELECT role FROM obj_members WHERE space = ? AND tree = 1 AND principal IN (SELECT value FROM json_each(?))`,
          space.id,
          JSON.stringify(above),
        ))
          bump(r.role)
      }
    }
    return best
  }

  /** whether a principal (not a caller) holds any role in a space */
  private principalRole(principal: string, space: Space): ObjRole | null {
    const info = this.host.principal(principal)
    if (!info) return null
    const kind = info.kind === "agent" ? "agent" : info.kind === "member" ? "member" : "human"
    return this.roleOf({ principal, kind, steward: kind !== "agent" && this.host.steward(principal) }, space)
  }

  /** the spaces the caller can see, with its role */
  visibleSpaces(caller: ObjCaller, includeArchived = false): { space: Space; role: ObjRole }[] {
    const rows = this.sql.all<SpaceRow>(
      `SELECT * FROM obj_spaces ${includeArchived ? "" : "WHERE archived_at IS NULL"} ORDER BY slug LIMIT ?`,
      this.limits.objSpacesMax * 4,
    )
    const out: { space: Space; role: ObjRole }[] = []
    for (const row of rows) {
      const space = this.load(row)
      const role = this.roleOf(caller, space)
      if (role) out.push({ space, role })
    }
    return out
  }

  /** whether a caller may see a space, for live watchers */
  sees(caller: ObjCaller, spaceId: string): boolean {
    const s = this.spaceById(spaceId)
    return !!s && this.roleOf(caller, s) !== null
  }

  private spaces(ctx: Ctx, p: Params): unknown {
    const list = p.space !== undefined ? [this.space(ctx, p.space)] : this.visibleSpaces(ctx.caller, p.include_archived === true)
    const principals = new Set<string>()
    const spaces = list.map(({ space, role }) => {
      this.maintain(ctx, space)
      const view = this.spaceView(this.spaceById(space.id)!, role, p.reviews === true)
      if (view.settings.review?.mode === "required" && view.settings.review.default_reviewer) principals.add(view.settings.review.default_reviewer)
      for (const m of view.members ?? []) principals.add(m.principal)
      principals.add(view.created_by)
      return view
    })
    return { spaces, principals: this.principalMap(principals) }
  }

  spaceView(space: Space, role: ObjRole | null, reviews = false): ObjSpaceView {
    const { review = NO_REVIEW, ...settings } = space.set
    const counts = one<{ n: number; open: number | null }>(
      this.sql,
      `SELECT COUNT(*) AS n, SUM(state_cat NOT IN ('completed', 'canceled')) AS open FROM obj_items WHERE space = ? AND archived_at IS NULL`,
      space.id,
    )!
    const labels = this.sql.all<RecordRow>(
      `SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL ORDER BY position, id LIMIT 501`,
      space.id,
    )
    const today = todayIn(space.timezone, this.host.now())
    const current = this.sql.all<RecordRow>(`SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL`, space.id).find((r) => {
      const d = json<{ starts_on: string; ends_on: string }>(r.data, { starts_on: "", ends_on: "" })
      return d.starts_on <= today && today <= d.ends_on
    })
    const view: ObjSpaceView = {
      id: space.id,
      address: this.spaceAddress(space),
      slug: space.slug,
      key: space.key,
      name: space.name,
      description: space.description,
      access: space.access,
      timezone: space.timezone,
      cycles: space.cyc,
      settings: reviews ? { ...settings, review } : settings,
      role,
      counts: { items: counts.n, open: counts.open ?? 0 },
      seq: space.seq,
      states: [...space.st].sort((a, b) => a.position - b.position),
      labels: labels.slice(0, 500).map((r) => this.labelView(r)),
      current_cycle: current ? this.cycleView(current, space) : null,
      created_at: iso(space.created_at)!,
      created_by: space.created_by,
      archived_at: iso(space.archived_at),
    }
    if (labels.length > 500) view.labels_truncated = true
    if (role === "admin")
      view.members = this.sql
        .all<{ principal: string; role: ObjRole; tree: number; added_by: string; added_at: number }>(
          `SELECT * FROM obj_members WHERE space = ? ORDER BY added_at, principal`,
          space.id,
        )
        .map((m) => ({ principal: m.principal, role: m.role, tree: m.tree === 1, added_by: m.added_by, added_at: iso(m.added_at)! }))
    return view
  }

  private settingsOf(value: unknown, base: ObjSpaceSettings, states: ObjState[]): ObjSpaceSettings {
    if (!isObj(value)) throw new RelayError("invalid_params", "settings is an object")
    const out = { ...base }
    for (const [k, v] of Object.entries(value)) {
      if (k === "review" && this.reviewsEnabled) out.review = reviewPolicy(v)
      else if (k === "agents_edit") {
        if (v !== "own" && v !== "all") throw new RelayError("invalid_params", "agents_edit is own or all")
        out.agents_edit = v
      } else if (k === "notify_ancestors") {
        if (typeof v !== "boolean") throw new RelayError("invalid_params", "notify_ancestors is a boolean")
        out.notify_ancestors = v
      } else if (k === "update_stale_days") {
        if (!Number.isInteger(v) || (v as number) < 1 || (v as number) > 365) throw new RelayError("invalid_params", "update_stale_days is 1 to 365")
        out.update_stale_days = v as number
      } else if (k === "repo") {
        if (v !== null && (typeof v !== "string" || !v.trim() || v.length > 256))
          throw new RelayError("invalid_params", "repo is owner/name or a URL prefix, or null")
        out.repo = v === null ? null : v.trim()
      } else if (k === "chat_retention_days") {
        if (!Number.isInteger(v) || (v as number) < 1 || (v as number) > 365) throw new RelayError("invalid_params", "chat_retention_days is 1 to 365")
        out.chat_retention_days = v as number
      } else if (k === "pr_source") {
        if (v !== null && v !== "gh" && v !== "none") throw new RelayError("invalid_params", "pr_source is gh or none")
        out.pr_source = v === "gh" ? "gh" : null
      } else if (k === "mirrors") {
        out.mirrors = mirrorsOf(v)
      } else if (k === "fleet") {
        if (typeof v !== "boolean") throw new RelayError("invalid_params", "fleet is a boolean")
        out.fleet = v
      } else if (k === "default_state" || k === "triage_state") {
        if (typeof v !== "string" || !states.some((s) => s.id === v)) throw new RelayError("invalid_params", `${k} names no state of the space`)
        out[k] = v
      } else throw new RelayError("invalid_params", `unknown setting ${k}`)
    }
    checkReviewDefaults(out, states)
    return out
  }

  private cycleSettings(value: unknown): ObjCycleSettings | null {
    if (value === null) return null
    if (!isObj(value)) throw new RelayError("invalid_params", "cycles is {weeks, starts_on, upcoming?, rollover?} or null")
    const weeks = value.weeks
    if (!Number.isInteger(weeks) || (weeks as number) < 1 || (weeks as number) > 8) throw new RelayError("invalid_params", "cycles.weeks is 1 to 8")
    if (typeof value.starts_on !== "string" || !DATE.test(value.starts_on) || Number.isNaN(timestampMs(`${value.starts_on}T00:00:00Z`)))
      throw new RelayError("invalid_params", "cycles.starts_on is a date")
    const upcoming = value.upcoming ?? 2
    if (!Number.isInteger(upcoming) || (upcoming as number) < 0 || (upcoming as number) > 6) throw new RelayError("invalid_params", "cycles.upcoming is 0 to 6")
    const rollover = value.rollover ?? true
    if (typeof rollover !== "boolean") throw new RelayError("invalid_params", "cycles.rollover is a boolean")
    return { weeks: weeks as number, starts_on: value.starts_on, upcoming: upcoming as number, rollover }
  }

  private spaceCreate(ctx: Ctx, p: Params): ObjSpaceView {
    const slug = typeof p.slug === "string" ? p.slug.trim() : ""
    if (!SPACE_SLUG.test(slug) || RESERVED_SLUGS.has(slug))
      throw new RelayError("invalid_params", "a space slug is lowercase letters, digits and '-', at most 32, and not local, me, relay, inbox, views or all")
    const key = typeof p.key === "string" ? p.key.trim() : ""
    if (!SPACE_KEY.test(key)) throw new RelayError("invalid_params", "a space key is an uppercase letter, then up to 9 uppercase letters or digits")
    if (one(this.sql, `SELECT 1 FROM obj_spaces WHERE slug = ?`, slug)) throw new RelayError("invalid_params", `space ${slug} exists`)
    if (one(this.sql, `SELECT 1 FROM obj_spaces WHERE key = ?`, key)) throw new RelayError("invalid_params", `key ${key} is taken`)
    const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM obj_spaces`)!.n
    if (n >= this.limits.objSpacesMax) throw new RelayError("too_large", `objSpacesMax: ${this.limits.objSpacesMax} spaces, and this would be ${n + 1}`)
    const name = p.name === undefined ? slug : str(p.name, "name", 64)
    const description = p.description === undefined ? "" : str(p.description, "description", 4096, { empty: true })
    this.scan(name, description)
    const access = p.access === undefined ? "private" : this.accessOf(p.access)
    const timezone = p.timezone === undefined ? "UTC" : validTimezone(p.timezone)
    const cycles = p.cycles === undefined ? null : this.cycleSettings(p.cycles)
    const states = DEFAULT_STATES.map((s) => ({ ...s }))
    const settings = p.settings === undefined ? DEFAULT_SETTINGS : this.settingsOf(p.settings, DEFAULT_SETTINGS, states)
    if (settings.review) this.reviewAdmin(ctx, "admin")
    const now = this.host.now()
    const id = newId("spc", now)
    this.sql.all(
      `INSERT INTO obj_spaces (id, slug, key, name, description, access, timezone, cycles, settings, states, next_number, seq, checked_on, created_at, created_by, archived_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 1, 0, NULL, ?, ?, NULL)`,
      id,
      slug,
      key,
      name,
      description,
      access,
      timezone,
      cycles ? JSON.stringify(cycles) : null,
      JSON.stringify(settings),
      JSON.stringify(states),
      now,
      ctx.caller.principal,
    )
    if (!ctx.caller.steward || ctx.caller.kind === "agent")
      this.sql.all(
        `INSERT INTO obj_members (space, principal, role, tree, added_by, added_at) VALUES (?, ?, 'admin', 0, ?, ?)`,
        id,
        ctx.caller.principal,
        ctx.caller.principal,
        now,
      )
    const space = this.spaceById(id)!
    const initial = settings.review?.mode === "required" ? this.resolvePolicy(ctx, space, settings.review) : null
    if (initial) this.sql.all("UPDATE obj_spaces SET settings = ? WHERE id = ?", JSON.stringify({ ...settings, review: initial }), id)
    this.sql.all("INSERT INTO obj_review_policy (space, generation) VALUES (?, ?)", id, initial ? 1 : 0)
    if (initial) fenceWriters(this.sql, this.host.sqliteReviewGuards ?? this.host.localSqlite)
    this.event(
      ctx,
      space,
      null,
      "space",
      initial ? { review: { from: NO_REVIEW, to: initial } } : null,
      { type: "space", id },
      this.policySummary(`created space ${slug}`, !!initial),
    )
    this.maintain(ctx, this.spaceById(id)!)
    return this.spaceView(this.spaceById(id)!, "admin", !!settings.review)
  }

  private accessOf(v: unknown): ObjAccess {
    if (v === "private" || v === "org_read" || v === "org_write") return v
    throw new RelayError("invalid_params", "access is private, org_read or org_write")
  }

  private mustAdmin(ctx: Ctx, role: ObjRole, what: string): void {
    if (ctx.caller.kind === "agent") throw new RelayError("scope_refused", `an agent never may ${what}: that is for the space's human admins`)
    if (role !== "admin") throw new RelayError("scope_refused", `only a space admin may ${what}`)
  }

  private spaceUpdate(ctx: Ctx, p: Params): ObjSpaceView {
    const { space, role } = this.space(ctx, p.space)
    this.mustAdmin(ctx, role, "change a space")
    if (!isObj(p.set)) throw new RelayError("invalid_params", "set is an object")
    const set = p.set
    if (isObj(set.settings) && "review" in set.settings) {
      this.reviewAdmin(ctx, role)
      if (Object.keys(set).length !== 1 || Object.keys(set.settings).length !== 1 || Object.keys(p).some((k) => !["space", "set", "reason"].includes(k)))
        throw new RelayError("invalid_params", "set only settings.review with a reason")
      const reason = this.reviewText(p.reason, "reason", 1024)
      const before = space.set.review ?? NO_REVIEW
      const review = this.resolvePolicy(ctx, space, reviewPolicy(set.settings.review))
      checkReviewDefaults({ ...space.set, review }, space.st)
      if (JSON.stringify(before) === JSON.stringify(review)) return this.spaceView(space, role, true)
      this.sql.all("UPDATE obj_spaces SET settings = ? WHERE id = ?", JSON.stringify({ ...space.set, review }), space.id)
      if (before.mode !== review.mode || (before.mode === "required" && review.mode === "required" && before.reviewer !== review.reviewer)) {
        if (before.mode === "none") fenceWriters(this.sql, this.host.sqliteReviewGuards ?? this.host.localSqlite)
        this.sql.all("INSERT INTO obj_review_policy (space, generation) VALUES (?, 1) ON CONFLICT(space) DO UPDATE SET generation = generation + 1", space.id)
        this.reconcileRounds(ctx, { space: space.id })
      }
      this.policyEvent(ctx, space, before, review, reason)
      return this.spaceView(this.spaceById(space.id)!, role, true)
    }
    const changes: Record<string, { from: unknown; to: unknown }> = {}
    const cols: Record<string, SqlValue> = {}
    for (const [k, v] of Object.entries(set)) {
      if (k === "name") cols.name = str(v, "name", 64)
      else if (k === "description") cols.description = str(v, "description", 4096, { empty: true })
      else if (k === "access") cols.access = this.accessOf(v)
      else if (k === "timezone") cols.timezone = validTimezone(v)
      else if (k === "cycles") {
        cols.cycles = JSON.stringify(this.cycleSettings(v))
        cols.checked_on = null
      } else if (k === "settings") cols.settings = JSON.stringify(this.settingsOf(v, space.set, space.st))
      else if (k === "archived") {
        if (typeof v !== "boolean") throw new RelayError("invalid_params", "archived is a boolean")
        cols.archived_at = v ? (space.archived_at ?? this.host.now()) : null
      } else throw new RelayError("invalid_params", `cannot set ${k} on a space`)
      changes[k] = { from: k === "archived" ? space.archived_at !== null : (space as unknown as Params)[k], to: v }
    }
    this.scan(String(cols.name ?? ""), String(cols.description ?? ""))
    if (cols.cycles === "null") cols.cycles = null
    if (!Object.keys(cols).length) return this.spaceView(space, role)
    this.sql.all(
      `UPDATE obj_spaces SET ${Object.keys(cols)
        .map((c) => `${c} = ?`)
        .join(", ")} WHERE id = ?`,
      ...Object.values(cols),
      space.id,
    )
    const fresh = this.spaceById(space.id)!
    if ("access" in cols || "archived_at" in cols) this.reconcileRounds(ctx, { space: fresh.id })
    this.event(ctx, fresh, null, "space", changes, { type: "space", id: space.id }, `changed ${Object.keys(changes).join(", ")}`)
    this.maintain(ctx, this.spaceById(space.id)!)
    return this.spaceView(this.spaceById(space.id)!, this.roleOf(ctx.caller, this.spaceById(space.id)!))
  }

  private spaceMember(ctx: Ctx, p: Params): ObjSpaceView {
    const { space, role } = this.space(ctx, p.space)
    this.mustAdmin(ctx, role, "change members")
    const principal = this.principalInput(ctx, p.principal, "principal")
    const info = this.host.principal(principal)!
    const now = this.host.now()
    if (p.remove === true) {
      const gone = this.sql.all(`DELETE FROM obj_members WHERE space = ? AND principal = ? RETURNING principal`, space.id, principal)
      if (!gone.length) throw new RelayError("not_found", `${info.address ?? info.name} is not a member of ${this.spaceAddress(space)}`)
      if (!this.principalRole(principal, space)) this.sql.all(`DELETE FROM obj_subs WHERE space = ? AND principal = ?`, space.id, principal)
      this.reconcileRounds(ctx, { space: space.id })
      this.event(ctx, space, null, "space", { member: { from: principal, to: null } }, { type: "member", id: principal }, `removed ${info.name}`)
      return this.spaceView(this.spaceById(space.id)!, this.roleOf(ctx.caller, this.spaceById(space.id)!))
    }
    const r = p.role ?? "member"
    if (r !== "admin" && r !== "member" && r !== "guest") throw new RelayError("invalid_params", "role is admin, member or guest")
    const tree = p.tree === true
    if (tree && info.kind !== "agent") throw new RelayError("invalid_params", "tree holds for an agent and its spawn descendants only")
    const existing = one(this.sql, `SELECT 1 FROM obj_members WHERE space = ? AND principal = ?`, space.id, principal)
    if (!existing) {
      const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM obj_members WHERE space = ?`, space.id)!.n
      if (n >= this.limits.objMembersMax) throw new RelayError("too_large", `objMembersMax: ${this.limits.objMembersMax} members, and this would be ${n + 1}`)
    }
    this.sql.all(
      `INSERT INTO obj_members (space, principal, role, tree, added_by, added_at) VALUES (?, ?, ?, ?, ?, ?)
       ON CONFLICT (space, principal) DO UPDATE SET role = excluded.role, tree = excluded.tree`,
      space.id,
      principal,
      r,
      tree ? 1 : 0,
      ctx.caller.principal,
      now,
    )
    this.reconcileRounds(ctx, { space: space.id })
    this.event(
      ctx,
      space,
      null,
      "space",
      { member: { from: null, to: { principal, role: r, tree } } },
      { type: "member", id: principal },
      `${info.name} is ${r}`,
    )
    return this.spaceView(this.spaceById(space.id)!, this.roleOf(ctx.caller, this.spaceById(space.id)!))
  }

  // ---------------------------------------------------------------- principals

  private principalInput(ctx: Ctx, v: unknown, field: string): string {
    if (typeof v !== "string" || !v.trim()) throw new RelayError("invalid_params", `${field} is a principal: an id, an address, me or member:<name>`)
    const t = v.trim()
    const id = t === "me" ? ctx.caller.principal : (this.host.resolve(t, ctx.caller) ?? (this.host.principal(t) ? t : null))
    const view = id ? this.host.principal(id) : null
    if (!id || !view) throw new RelayError("not_found", `no principal ${t}`)
    return ctx.caller.kind === "member" && view.kind === "human" ? ctx.caller.principal : id
  }

  private principalMap(ids: Iterable<string | null | undefined>): ObjPrincipals {
    const out: ObjPrincipals = {}
    for (const id of ids) {
      if (!id || id in out || id === "system") continue
      out[id] = this.host.principal(id) ?? { id, kind: "agent", address: null, name: "gone" }
    }
    return out
  }

  private scan(...texts: string[]): void {
    for (const t of texts) if (t && this.host.secret(t)) throw new RelayError("secret_refused", "that text holds a credential: remove it, then try again")
  }

  // ---------------------------------------------------------------- items: resolution and rights

  private itemRow(id: string): ItemRow | undefined {
    return one<ItemRow>(this.sql, `SELECT * FROM obj_items WHERE id = ?`, id)
  }

  /** an item by id, short id or address, visible to the caller */
  private item(ctx: Ctx, ref: unknown, field = "item"): { item: ItemRow; space: Space; role: ObjRole } {
    if (typeof ref !== "string" || !ref.trim()) throw new RelayError("invalid_params", `${field} is an id, a short id like SCP-142 or an address`)
    const t = ref.trim()
    let row: ItemRow | undefined
    const parts = t.split("/")
    if (t.startsWith("obj_")) row = this.itemRow(t)
    else if (parts.length === 1 && SHORT_ID.test(t)) row = this.byShortId(t)
    else if (parts.length >= 3 && this.host.isHome(parts[0]!)) {
      const space = one<SpaceRow>(this.sql, `SELECT * FROM obj_spaces WHERE slug = ?`, parts[1]!)
      if (space) {
        if (parts.length === 3 && SHORT_ID.test(parts[2]!)) {
          row = this.byShortId(parts[2]!)
          if (row && row.space !== space.id) row = undefined
        } else row = this.bySlugPath(space.id, parts.slice(2))
      }
    }
    const space = row ? this.spaceById(row.space) : undefined
    const role = space ? this.roleOf(ctx.caller, space) : null
    if (!row || !space || !role) throw new RelayError("not_found", `no item ${t}`)
    ctx.touched?.add(space.id)
    if (ctx.inTx && space.checked_on !== todayIn(space.timezone, this.host.now())) {
      this.maintain(ctx, space)
      return { item: this.itemRow(row.id)!, space: this.spaceById(space.id)!, role }
    }
    return { item: row, space, role }
  }

  private byShortId(text: string): ItemRow | undefined {
    const m = SHORT_ID.exec(text)!
    return one<ItemRow>(this.sql, `SELECT i.* FROM obj_items i JOIN obj_spaces s ON s.id = i.space WHERE s.key = ? AND i.number = ?`, m[1]!, Number(m[2]))
  }

  private bySlugPath(space: string, slugs: string[]): ItemRow | undefined {
    let parent: string | null = null
    let row: ItemRow | undefined
    for (const slug of slugs) {
      row = one<ItemRow>(
        this.sql,
        `SELECT * FROM obj_items WHERE space = ? AND kind = 'project' AND slug = ? AND ${parent === null ? "parent IS NULL" : "parent = ?"}`,
        ...([space, slug, ...(parent === null ? [] : [parent])] as SqlValue[]),
      )
      if (!row) return undefined
      parent = row.id
    }
    return row
  }

  /** whether the caller may edit an item's fields (section 7.3) */
  private canEdit(ctx: Ctx, role: ObjRole, space: Space, item: ItemRow): boolean {
    if (ctx.caller.readOnly) return false
    if (role === "admin") return true
    if (role === "guest") return false
    if (ctx.caller.kind !== "agent") return true
    if (space.set.agents_edit === "all" || item.creator === ctx.caller.principal) return true
    const me = ctx.caller.principal
    const agents = new Set<string>()
    if (item.agent) agents.add(item.agent)
    const above = pathIds(item.path).filter((id) => id !== item.id)
    if (above.length)
      for (const r of this.sql.all<{ agent: string }>(
        `SELECT agent FROM obj_items WHERE id IN (SELECT value FROM json_each(?)) AND agent IS NOT NULL`,
        JSON.stringify(above),
      ))
        agents.add(r.agent)
    if (agents.has(me)) return true
    for (const a of agents) if (this.host.authority(me, a) || this.host.authority(a, me)) return true
    return false
  }

  private mustEdit(ctx: Ctx, role: ObjRole, space: Space, item: ItemRow): void {
    if (!this.canEdit(ctx, role, space, item))
      throw new RelayError(
        "scope_refused",
        ctx.caller.kind === "agent" && role !== "guest"
          ? `${this.shortId(space, item)} is not yours to change: an agent edits items it or its tree works on, or that it created`
          : `you may not change ${this.shortId(space, item)}`,
      )
  }

  private shortId(space: Pick<SpaceRow, "key">, item: Pick<ItemRow, "number">): string {
    return `${space.key}-${item.number}`
  }

  private itemAddress(space: Pick<SpaceRow, "slug">, item: Pick<ItemRow, "number">, key: string): string {
    return `${this.host.home()}/${space.slug}/${key}-${item.number}`
  }

  itemTopic(space: Pick<SpaceRow, "slug">, item: Pick<ItemRow, "number"> | null): string {
    return `${this.host.home()}/#obj.${space.slug}${item ? `.${item.number}` : ""}`
  }

  // ---------------------------------------------------------------- independent review

  private checkReviewFilter(f: ObjFilter): void {
    if (!this.reviewsEnabled && (namesField(f, "review") || namesField(f, "reviewer")))
      throw new RelayError("invalid_params", "review filters are not supported here")
  }

  get reviewsEnabled(): boolean {
    const h = this.host
    return h.reviews !== false && !!h.controller && !!h.verifiedRoot && !!h.identityRevision && !!h.descendants && !!h.reviewPass && !!h.humanCount
  }

  private checkWriter(): void {
    if (this.reviewsEnabled) return
    // Another writer may enable review between calls. Only the positive result is permanent.
    this.reviewRequired ||= !!one(this.sql, "SELECT 1 FROM obj_review_policy WHERE space = ''")
    if (this.reviewRequired) throw new RelayError("unavailable", "this home requires review support")
  }

  private systemCaller(ctx: Ctx): boolean {
    return ctx.caller.principal === "system" || this.host.principal(ctx.caller.principal)?.kind === "system"
  }

  private reviewActor(ctx: Ctx): void {
    if (this.systemCaller(ctx)) throw new RelayError("scope_refused", "only members may write reviews")
  }

  private policySummary(summary: string, enabled: boolean): string {
    return enabled && this.host.humanCount?.() === 1 ? `${summary}. Independent review needs a second human account.` : summary
  }

  private policyEvent(ctx: Ctx, space: Space, before: ObjReviewPolicy, review: ObjReviewPolicy, reason: string): void {
    this.event(
      ctx,
      space,
      null,
      "space",
      { review: { from: before, to: review }, reason: { from: null, to: reason } },
      { type: "space", id: space.id },
      this.policySummary("changed review policy", before.mode === "none" && review.mode === "required"),
    )
  }

  private reviewAdmin(ctx: Ctx, role: ObjRole): void {
    if (!this.reviewsEnabled) throw new RelayError("invalid_params", "review is not supported here")
    this.reviewActor(ctx)
    this.mustAdmin(ctx, role, "set review policy")
  }

  private reviewText(value: unknown, field: string, limit = 16384): string {
    if (typeof value !== "string" || !value.trim()) throw new RelayError("invalid_params", `${field} requires nonblank text`)
    if (bytes(value) > limit) throw new RelayError("too_large", `${field} is at most ${limit} bytes`)
    this.scan(value)
    return value
  }

  private reviewerInput(ctx: Ctx, input: string): string {
    const t = input.trim()
    if (!homeReviewer(this.host, t)) throw new RelayError("not_found", "no such principal")
    const id = t === "me" ? ctx.caller.principal : (this.host.resolve(t, ctx.caller) ?? t)
    const p = this.host.principal(id)
    if (!p || (p.address && !homeReviewer(this.host, p.address))) throw new RelayError("not_found", "no such principal")
    return id
  }

  private resolvePolicy(ctx: Ctx, space: Space, policy: ObjReviewPolicy): ObjReviewPolicy {
    if (policy.mode === "none" || !policy.default_reviewer) return policy
    const id = this.reviewerInput(ctx, policy.default_reviewer)
    if (!reviewCandidate(this.host, policy, id, (p) => this.principalRole(p, space))) ineligible()
    return { ...policy, default_reviewer: id }
  }

  private generation(space: Space): number {
    if (space.reviewPage) return space.reviewPage.generation
    return one<{ generation: number }>(this.sql, "SELECT generation FROM obj_review_policy WHERE space = ?", space.id)?.generation ?? 0
  }

  private reviewLinks(ids: string): Map<string, MaterialLink[]> {
    const links = new Map<string, MaterialLink[]>()
    const rows = this.sql.all<{ item: string; url: string; kind: string; meta: string }>(
      "SELECT item, url, kind, meta FROM obj_links WHERE item IN (SELECT value FROM json_each(?)) AND removed_at IS NULL",
      ids,
    )
    for (const { item, url, kind, meta } of rows) {
      const link = { url, kind, meta: json(meta, {}) }
      const group = links.get(item)
      if (group) group.push(link)
      else links.set(item, [link])
    }
    return links
  }

  private material(item: ItemRow): string {
    return reviewMaterial(item, this.reviewLinks(JSON.stringify([item.id])).get(item.id) ?? [])
  }

  private latestReview(item: string): ReviewRow | undefined {
    return one<ReviewRow>(this.sql, "SELECT r.* FROM obj_review_items p JOIN obj_reviews r ON r.id = p.latest_id WHERE p.item = ?", item)
  }

  private latestReviews(ids: string): Map<string, ObjReviewSummary["latest"]> {
    const rows = this.sql.all<{ item: string } & NonNullable<ObjReviewSummary["latest"]>>(
      `SELECT p.item, r.id, r.reviewer, r.requested_by, r.version, r.material, r.state, r.used_version
       FROM obj_review_items p JOIN obj_reviews r ON r.id = p.latest_id WHERE p.item IN (SELECT value FROM json_each(?))`,
      ids,
    )
    return new Map(rows.map(({ item, ...latest }) => [item, latest]))
  }

  private saveContributors(item: ItemRow, ids: string[]): void {
    const next = JSON.stringify(ids)
    if (next === item.review_contributors) return
    this.sql.all("UPDATE obj_items SET review_contributors = ? WHERE id = ?", next, item.id)
    item.review_contributors = next
  }

  private eligibleController(space: Space, item: ItemRow, reviewer: string, ids: string[]): string | null {
    const candidates = space.reviewPage?.candidates
    let candidate = candidates?.get(reviewer)
    if (candidate === undefined) {
      candidate = reviewCandidate(this.host, space.set.review ?? NO_REVIEW, reviewer, (p) => this.principalRole(p, space))
      candidates?.set(reviewer, candidate)
    }
    return candidate && independentReviewer(this.host, candidate, item, ids) ? candidate.controller : null
  }

  private dismissal(space: Space, item: ItemRow, round: ReviewRow, checkMaterial: boolean): ObjReview["dismissal"] {
    return dismissalCause(
      space.set.review?.mode !== "required" || round.generation !== this.generation(space),
      space.archived_at !== null,
      item.state_cat,
      () => this.eligibleController(space, item, round.reviewer, json(item.review_contributors, [])) === round.reviewer_controller,
      () => checkMaterial && round.material !== this.material(item),
    )
  }

  private reviewChange(ctx: Ctx, space: Space, item: ItemRow, before: ReviewRow | null, after: RoundEvent): number {
    const change = reviewEvent(before, after)
    return this.event(ctx, space, item, "updated", change.changes, null, change.summary, ctx.caller.principal, [], change)
  }

  private dismiss(ctx: Ctx, space: Space, item: ItemRow, round: ReviewRow, reason: NonNullable<ObjReview["dismissal"]>): void {
    const dismissed = one<ReviewRow>(
      this.sql,
      `UPDATE obj_reviews SET state = 'dismissed', dismissal = ?, dismissed_at = ?
      WHERE id = ? AND used_version IS NULL AND state IN ('requested', 'approved') RETURNING *`,
      reason,
      this.host.now(),
      round.id,
    )
    if (dismissed) this.reviewChange(ctx, space, item, round, dismissed)
  }

  private reconcileItem(ctx: Ctx, space: Space, item: ItemRow): void {
    if (space.set.review?.mode !== "required") return
    const round = this.latestReview(item.id)
    if (!outstanding(round)) return
    const why = this.dismissal(space, item, round, true)
    if (why) this.dismiss(ctx, space, item, round, why)
  }

  private reviewSpaces(rounds: ReviewRow[]): Map<string, Space> {
    const ids = JSON.stringify([...new Set(rounds.map((r) => r.space))])
    const spaces = new Map<string, Space>()
    for (const row of this.sql.all<SpaceRow & { generation: number }>(
      `SELECT s.*, IFNULL(p.generation, 0) AS generation FROM obj_spaces s LEFT JOIN obj_review_policy p ON p.space = s.id
       WHERE s.id IN (SELECT value FROM json_each(?))`,
      ids,
    )) {
      const space = this.load(row)
      space.reviewPage = { generation: row.generation, members: new Map(), candidates: new Map() }
      spaces.set(space.id, space)
    }
    for (const m of this.sql.all<{ space: string; principal: string; role: ObjRole; tree: number }>(
      "SELECT space, principal, role, tree FROM obj_members WHERE space IN (SELECT value FROM json_each(?))",
      ids,
    ))
      spaces.get(m.space)!.reviewPage!.members.set(m.principal, m)
    return spaces
  }

  private reconcileRounds(ctx: Ctx, scope?: { space: string } | { continued: string } | { endpoints: string[]; binding: string | undefined }): void {
    const args: SqlValue[] = []
    let filter = ""
    if (scope && "space" in scope) {
      filter = "AND space = ?"
      args.push(scope.space)
    } else if (scope && "continued" in scope) {
      filter = "AND (reviewer = ? OR requested_by = ? OR item IN (SELECT id FROM obj_items WHERE last_agent = ?))"
      args.push(scope.continued, scope.continued, scope.continued)
    } else if (scope) {
      const { endpoints, binding } = scope
      filter = `AND item IN (
        WITH changed AS (SELECT value AS id FROM json_each(?))
        SELECT item FROM obj_reviews WHERE reviewer IN changed AND state IN ('requested', 'approved') AND used_version IS NULL
        UNION SELECT id FROM obj_items WHERE agent IN changed
        UNION SELECT id FROM obj_items WHERE last_agent IN changed
        ${binding ? "UNION SELECT id FROM obj_items WHERE owner = ?" : ""}
      )`
      args.push(JSON.stringify(endpoints))
      if (binding) args.push(binding)
    }
    let after = ""
    for (;;) {
      const rounds = this.sql.all<ReviewRow>(
        `SELECT * FROM obj_reviews WHERE used_version IS NULL AND state IN ('requested', 'approved')
          AND item > ? ${filter} ORDER BY item LIMIT ?`,
        after,
        ...args,
        RELEASE_PAGE,
      )
      if (!rounds.length) return
      const items = new Map(
        this.sql
          .all<ItemRow>("SELECT * FROM obj_items WHERE id IN (SELECT value FROM json_each(?))", JSON.stringify(rounds.map((r) => r.item)))
          .map((item) => [item.id, item]),
      )
      const spaces = this.reviewSpaces(rounds)
      const dismissals: { round: ReviewRow; item: ItemRow; space: Space; reason: NonNullable<ObjReview["dismissal"]> }[] = []
      const check = () => {
        for (const round of rounds) {
          const item = items.get(round.item)!
          if (!scope) this.saveContributors(item, addContributors(this.host, json(item.review_contributors, []), item, "rebind"))
          const home = spaces.get(item.space)!
          const why = this.dismissal(home, item, round, false)
          if (why) dismissals.push({ round, item, space: home, reason: why })
        }
      }
      if (this.host.reviewPass) {
        const ids = new Set(rounds.map((r) => r.reviewer))
        for (const item of items.values()) {
          if (item.agent) ids.add(item.agent)
          if (item.last_agent) ids.add(item.last_agent)
        }
        this.host.reviewPass([...ids], check)
      } else check()
      for (const d of dismissals) this.dismiss(ctx, d.space, d.item, d.round, d.reason)
      if (rounds.length < RELEASE_PAGE) break
      after = rounds.at(-1)!.item
    }
  }

  /** Host disqualifications must survive a refused call or a rolled-back batch. */
  private reconcileHost(): void {
    const revision = this.host.identityRevision?.() ?? 0
    if (this.reconciledRevision === revision) return
    const ctx: Ctx = { caller: { principal: "system", kind: "human", steward: true }, events: [], deliveries: [], inTx: true }
    this.tx(() => {
      this.reconcileRounds(ctx)
      this.checkIdentityRevision(revision)
    })
    this.reconciledRevision = revision
    this.emit(ctx)
  }

  /** Retirement during a heal is provisional until the host has moved the session's references. */
  transferSession(transfer: () => void): void {
    const previous = this.transferringSession
    this.transferringSession = true
    try {
      transfer()
    } finally {
      this.transferringSession = previous
    }
  }

  /** Runs in the heal transaction, after release and before the final placement check. */
  principalContinued(retired: string, survivor: string): Ctx["events"] {
    this.sql.all("UPDATE obj_items SET last_agent = ? WHERE last_agent = ?", survivor, retired)
    if (!one(this.sql, "SELECT 1 FROM obj_review_policy WHERE space = ''")) return []
    const ctx: Ctx = { caller: { principal: "system", kind: "human", steward: true }, events: [], deliveries: [], inTx: true }
    for (const column of ["reviewer", "requested_by"]) {
      this.sql.all(
        `UPDATE obj_reviews SET ${column} = ? WHERE ${column} = ? AND used_version IS NULL AND state IN ('requested', 'approved')`,
        survivor,
        retired,
      )
    }
    const changed = this.sql.all<SpaceRow>(
      `UPDATE obj_spaces SET settings = json_set(settings, '$.review.default_reviewer', ?)
       WHERE CASE WHEN json_valid(settings) THEN json_extract(settings, '$.review.default_reviewer') END = ? RETURNING *`,
      survivor,
      retired,
    )
    for (const row of changed) {
      const space = this.load(row)
      const review = space.set.review!
      const before = { ...review, default_reviewer: retired }
      const reason = reviewCandidate(this.host, review, survivor, (p) => this.principalRole(p, space))
        ? "the default reviewer's session continued under another endpoint"
        : "the default reviewer's session continued under an endpoint that cannot review in this space"
      this.policyEvent(ctx, space, before, review, reason)
    }
    this.reconcileRounds(ctx, { continued: survivor })
    return ctx.events
  }

  /** runs inside the identity transaction. The host enlists the returned events in its outbox. */
  identityChanged(endpoints: string[], binding?: string): Ctx["events"] {
    if (this.transferringSession || !this.reviewsEnabled || !endpoints.length) return []
    const revision = this.host.identityRevision?.() ?? 0
    const ctx: Ctx = { caller: { principal: "system", kind: "human", steward: true }, events: [], deliveries: [], inTx: true }
    if (one(this.sql, "SELECT 1 FROM obj_reviews WHERE used_version IS NULL AND state IN ('requested', 'approved') LIMIT 1")) {
      // The endpoint list covers only the latest revision.
      const below = this.reconciledRevision === revision - 1 ? this.host.descendants?.(endpoints) : undefined
      this.reconcileRounds(ctx, below ? { endpoints: [...endpoints, ...below], binding } : undefined)
    }
    this.checkIdentityRevision(revision)
    this.reconciledRevision = revision
    return ctx.events
  }

  /** a controller transfer also records the new binding on items without a round */
  controllerChanged(principal: string): Ctx["events"] {
    let after = ""
    for (;;) {
      const items = this.sql.all<ItemRow>(
        "SELECT * FROM obj_items WHERE (agent = ? OR owner = ?) AND id > ? ORDER BY id LIMIT ?",
        principal,
        principal,
        after,
        RELEASE_PAGE,
      )
      for (const item of items) this.saveContributors(item, addContributors(this.host, json(item.review_contributors, []), item, "rebind"))
      if (items.length < RELEASE_PAGE) break
      after = items.at(-1)!.id
    }
    return this.identityChanged([principal], principal)
  }

  private checkIdentityRevision(expected: number): void {
    if ((this.host.identityRevision?.() ?? 0) !== expected) throw new RelayError("unavailable", "review identities changed during the transaction")
  }

  private childAdded(ctx: Ctx, space: Space, parent: string): void {
    if (space.set.review?.mode === "required") protectCompleted(space.set.review, this.itemRow(parent)!, true)
    this.sql.all("UPDATE obj_items SET child_epoch = child_epoch + 1 WHERE id = ?", parent)
    if (space.set.review?.mode === "required") this.reconcileItem(ctx, space, this.itemRow(parent)!)
  }

  private approval(space: Space, item: ItemRow): string | null {
    const round = this.latestReview(item.id)
    return outstanding(round) && round.state === "approved" && !this.dismissal(space, item, round, true) ? round.id : null
  }

  private reviewCall(ctx: Ctx, method: string, p: Params): unknown {
    const request = method === "obj_review_request"
    const list = method === "obj_reviews"
    const fields = list
      ? ["cursor", "limit"]
      : request
        ? ["reviewer", "if_version", "if_material", "if_review", "request_note"]
        : ["review", "decision", "comment"]
    if (Object.keys(p).some((k) => k !== "item" && !fields.includes(k))) throw new RelayError("invalid_params", "unknown review parameter")
    if (list) return this.reviewList(ctx, p)
    const note = request ? p.request_note : p.comment
    const text = note === undefined && (request || p.decision !== "changes_requested") ? null : this.reviewText(note, request ? "request_note" : "comment")
    if (request) {
      if (
        typeof p.reviewer !== "string" ||
        !p.reviewer.trim() ||
        !Number.isSafeInteger(p.if_version) ||
        typeof p.if_material !== "string" ||
        !/^[a-f0-9]{64}$/.test(p.if_material) ||
        !(p.if_review === null || (typeof p.if_review === "string" && p.if_review.trim()))
      )
        throw new RelayError("invalid_params", "name one reviewer and supply if_version, if_material and if_review")
    } else if (typeof p.review !== "string" || !p.review.trim() || (p.decision !== "approved" && p.decision !== "changes_requested"))
      throw new RelayError("invalid_params", "name a review and decide approved or changes_requested")
    const { item, space, role } = this.item(ctx, p.item)
    this.reviewActor(ctx)
    if (role === "guest") throw new RelayError("scope_refused", "only members may write reviews")
    let round: ReviewRow
    let wake: Params | undefined
    if (request) {
      this.mustEdit(ctx, role, space, item)
      if (p.if_version !== item.version) throw new RelayError("conflict", "item version changed", undefined, { version: item.version })
      if (space.set.review?.mode !== "required" || space.archived_at !== null || item.archived_at !== null || DONE.has(item.state_cat))
        throw new RelayError("invalid_params", "review requires open work in a space with required review")
      const latest = this.latestReview(item.id)
      const material = this.material(item)
      if ((latest?.id ?? null) !== p.if_review || material !== p.if_material) staleReview()
      const result = this.requestReview(ctx, space, item, this.reviewerInput(ctx, p.reviewer as string), latest, material, text)
      round = typeof result === "string" ? ineligible(result) : result
    } else {
      const target = one<ReviewRow>(this.sql, "SELECT * FROM obj_reviews WHERE id = ? AND item = ?", p.review as string, item.id)
      if (!target) throw new RelayError("not_found", "no such review")
      if (ctx.caller.principal !== target.reviewer) throw new RelayError("scope_refused", "only the named reviewer can decide")
      if (target.state !== "requested" || target.id !== this.latestReview(item.id)?.id || this.dismissal(space, item, target, true)) staleReview()
      const decision = p.decision as string
      round =
        one<ReviewRow>(
          this.sql,
          `UPDATE obj_reviews SET state = ?, decision = ?, decided_at = ?, comment = ?
        WHERE id = ? AND state = 'requested' RETURNING *`,
          decision,
          decision,
          this.host.now(),
          text,
          target.id,
        ) ?? staleReview()
      this.reviewChange(ctx, space, item, target, round)
      if (decision === "changes_requested") {
        const patch = sendBackPatch(item.kind, space.st)
        const mark = ctx.deliveries.length
        const sent = patch ? this.write(ctx, space, role, item, patch, { skipStateWake: true }) : item
        this.withhold(ctx, round.requested_by, item.id, mark)
        wake = this.implicitWake(ctx, this.spaceById(space.id)!, sent, "sent_back", true)
      }
    }
    return { review: reviewView(round), ...(wake ? { wake } : {}), principals: this.principalMap([round.requested_by, round.reviewer]) }
  }

  private requestReview(
    ctx: Ctx,
    space: Space,
    item: ItemRow,
    reviewer: string,
    latest: ReviewRow | undefined,
    material: string,
    note: string | null,
  ): ReviewRow | keyof typeof reviewRefusals {
    const prior = json<string[]>(item.review_contributors, [])
    if (prior.includes(UNKNOWN_CONTROLLER)) return "contributor"
    const requester = ctx.caller.principal
    const requesterController = (this.host.contributionController ?? this.host.controller)?.call(this.host, requester)
    if (!requesterController) return "requester"
    const ids = addContributors(this.host, prior, item, { requesterController })
    const controller = this.eligibleController(space, item, reviewer, ids)
    if (!controller) return "reviewer"
    if (outstanding(latest)) this.dismiss(ctx, space, item, latest, "replaced")
    this.saveContributors(item, ids)
    const now = this.host.now()
    const id = newId("rvw", now)
    const seq = this.reviewChange(ctx, space, item, null, {
      id,
      state: "requested",
      used_version: null,
      dismissal: null,
      requested_by: requester,
      reviewer,
    })
    const round = one<ReviewRow>(
      this.sql,
      `INSERT INTO obj_reviews
      (id, space, item, requested_by, reviewer, reviewer_controller, version, material, generation, request_seq, requested_at, request_note, state)
      VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, 'requested') RETURNING *`,
      id,
      space.id,
      item.id,
      requester,
      reviewer,
      controller,
      item.version,
      material,
      this.generation(space),
      seq,
      now,
      note,
    )!
    this.sql.all("INSERT INTO obj_review_items (item, latest_id) VALUES (?, ?) ON CONFLICT(item) DO UPDATE SET latest_id = excluded.latest_id", item.id, id)
    return round
  }

  private reviewList(ctx: Ctx, p: Params): unknown {
    const limit = p.limit === undefined ? Math.min(50, this.limits.objPageMax) : p.limit
    if (typeof limit !== "number" || !Number.isInteger(limit) || limit < 1 || limit > this.limits.objPageMax)
      throw new RelayError("invalid_params", `limit is 1 to ${this.limits.objPageMax}`)
    const { item, space } = this.item(ctx, p.item)
    this.maintain(ctx, space)
    const fresh = this.itemRow(item.id)!
    const [id, before] = p.cursor == null ? [item.id, Number.MAX_SAFE_INTEGER] : decodeCursor(p.cursor, 2)
    if (id !== item.id || typeof before !== "number" || !Number.isSafeInteger(before) || before < 1)
      throw new RelayError("invalid_params", "invalid review cursor")
    const rows = this.sql.all<ReviewRow>(
      "SELECT * FROM obj_reviews WHERE item = ? AND request_seq < ? ORDER BY request_seq DESC LIMIT ?",
      item.id,
      before,
      limit + 1,
    )
    const reviews = rows.slice(0, limit).map(reviewView)
    return {
      reviews,
      cursor: rows.length > limit ? encodeCursor([item.id, reviews.at(-1)!.request_seq]) : null,
      principals: this.principalMap(reviews.flatMap((r) => [r.requested_by, r.reviewer])),
      version: fresh.version,
      material: this.material(fresh),
      latest_id: this.latestReview(item.id)?.id ?? null,
    }
  }

  // ---------------------------------------------------------------- items: create and update

  private create(ctx: Ctx, p: Params): ObjItemView {
    let space: Space
    let role: ObjRole
    let parent: ItemRow | null = null
    if (p.parent !== undefined && p.parent !== null) {
      const found = this.item(ctx, p.parent, "parent")
      parent = found.item
      space = found.space
      role = found.role
      if (p.space !== undefined && this.space(ctx, p.space).space.id !== space.id) throw new RelayError("invalid_params", "a parent is in the same space")
    } else {
      const found = this.space(ctx, p.space)
      space = found.space
      role = found.role
    }
    if (space.archived_at !== null) throw new RelayError("invalid_params", `${this.spaceAddress(space)} is archived`)
    let fields: Params = { ...p }
    const children: Params[] = []
    if (p.template !== undefined) {
      const tpl = this.recordRow(ctx, "template", p.template)
      if (tpl.space !== space.id) throw new RelayError("invalid_params", "the template is of another space")
      const data = json<{ kind: ObjKind; fields: Params; children: Params[] }>(tpl.data, { kind: "issue", fields: {}, children: [] })
      fields = { ...data.fields, kind: data.kind, ...p }
      children.push(...data.children)
    }
    const kind = fields.kind
    if (kind !== "initiative" && kind !== "project" && kind !== "issue") throw new RelayError("invalid_params", "kind is initiative, project or issue")
    if (ctx.caller.readOnly || (role === "guest" && kind !== "issue")) throw new RelayError("scope_refused", "a guest only files issues")
    if (ctx.caller.kind === "agent" && kind !== "issue") {
      if (kind === "initiative" ? space.set.agents_edit !== "all" : !parent || !this.canEdit(ctx, role, space, parent))
        throw new RelayError("scope_refused", "an agent creates a project only under a project it works on")
    }
    if (role === "guest") {
      const extra = Object.keys(fields).filter((k) => fields[k] !== undefined && !GUEST_FIELDS.has(k))
      if (extra.length) throw new RelayError("scope_refused", `a guest files an issue to triage, without ${extra.join(", ")}`)
    }
    const count = space.next_number - 1
    if (count >= this.limits.objItemsMax) throw new RelayError("too_large", `objItemsMax: ${this.limits.objItemsMax} items, and this would be ${count + 1}`)
    const now = this.host.now()
    const id = newId("obj", now)
    const number = space.next_number
    const title = str(fields.title, "title", TITLE_CHARS)
    const body = fields.body === undefined ? "" : text(fields.body, "body")
    this.scan(title, body)
    const base: ItemRow = {
      review_contributors: "[]",
      child_epoch: 0,
      id,
      space: space.id,
      number,
      kind,
      slug: null,
      title,
      body,
      state: null,
      status: null,
      state_cat: "backlog",
      priority: 0,
      prio_rank: 5,
      estimate: null,
      due: null,
      start_on: null,
      target_on: null,
      owner: null,
      agent: null,
      creator: ctx.caller.principal,
      parent: null,
      project: null,
      path: `/${id}/`,
      depth: 0,
      cycle: null,
      milestone: null,
      members: kind === "project" ? "[]" : null,
      rank: "",
      ext_key: null,
      last_agent: null,
      health: null,
      health_at: null,
      r_issues: 0,
      r_completed: 0,
      r_started: 0,
      r_canceled: 0,
      p_total: 0,
      p_completed: 0,
      p_started: 0,
      p_canceled: 0,
      created_at: now,
      updated_at: now,
      started_at: null,
      completed_at: null,
      canceled_at: null,
      archived_at: null,
      version: 1,
    }
    if (kind === "issue") {
      const st = role === "guest" ? space.set.triage_state : space.set.default_state
      base.state = st
      base.state_cat = this.stateOf(space, st).category
    } else {
      base.status = "planned"
      base.state_cat = STATUS_CAT.planned
    }
    if (parent) {
      this.checkParent(kind, parent)
      base.parent = parent.id
      base.path = `${parent.path}${id}/`
      base.depth = parent.depth + 1
      if (base.depth >= this.limits.objDepthMax) throw new RelayError("invalid_params", `objDepthMax: items nest at most ${this.limits.objDepthMax} deep`)
      base.project = parent.kind === "project" ? parent.id : parent.project
      base.owner = parent.owner
    }
    if (!base.owner && ctx.caller.kind !== "agent") base.owner = ctx.caller.principal
    const last = one<{ rank: string }>(
      this.sql,
      `SELECT rank FROM obj_items WHERE space = ? AND ${base.parent ? "parent = ?" : "parent IS NULL"} ORDER BY rank DESC LIMIT 1`,
      ...([space.id, ...(base.parent ? [base.parent] : [])] as SqlValue[]),
    )
    base.rank = rankAfter(last?.rank ?? null)
    if (kind === "project") base.slug = this.freeSlug(space.id, base.parent, fields.slug ?? title, fields.slug !== undefined)
    const { slug: _s, kind: _k, space: _sp, parent: _p, title: _t, body: _b, template: _tp, subscribe: _sub, created_at: createdAt, ...given } = fields
    const { set: settable, external } = this.itemExternal(given)
    if (createdAt !== undefined) {
      if (role !== "admin" || settable.ext_key === undefined || settable.ext_key === null)
        throw new RelayError(role === "admin" ? "invalid_params" : "scope_refused", "only a space admin sets created_at, and only with an ext_key")
      const at = typeof createdAt === "string" ? timestampMs(createdAt) : Number.NaN
      if (Number.isNaN(at) || at > now) throw new RelayError("invalid_params", "created_at is an RFC 3339 timestamp with an offset, no later than now")
      base.created_at = at
    }
    const after = this.applyFields(ctx, space, role, base, settable, true)
    const ext = external ? this.planExternal(space, "item", after.id, external, after.ext_key === null ? 0 : 1) : null
    checkReviewWrite(space.set.review, after)
    requireApproval(space.set.review, null, after.state_cat, settable, () => null)
    after.review_contributors = JSON.stringify(addContributors(this.host, [], after, "create"))
    this.sql.all(`UPDATE obj_spaces SET next_number = next_number + 1 WHERE id = ?`, space.id)
    const cols = Object.keys(after) as (keyof ItemRow)[]
    this.sql.all(`INSERT INTO obj_items (${cols.join(", ")}) VALUES (${cols.map(() => "?").join(", ")})`, ...cols.map((c) => after[c] as SqlValue))
    this.writeSide(ctx, after, settable)
    ext?.apply()
    this.index(after)
    this.bumpAncestors(after.path, after.id, contribution(after))
    if (after.parent) this.childAdded(ctx, space, after.parent)
    if (after.cycle && after.kind === "issue") this.noteCycleAdd(after.cycle, after.estimate ?? 1, todayIn(space.timezone, now))
    const subs = new Set<string>([after.owner, after.agent].filter((x): x is string => !!x))
    if (p.subscribe !== false) subs.add(ctx.caller.principal)
    for (const s of subs) this.sub(after.id, s, space.id)
    const fresh = this.spaceById(space.id)!
    this.event(ctx, fresh, after, "created", null, null, `created ${kind} ${title}`)
    if (after.agent && after.agent !== ctx.caller.principal)
      this.event(ctx, this.spaceById(space.id)!, after, "assigned", { agent: { from: null, to: after.agent } }, null, `assigned to ${this.nameOf(after.agent)}`)
    if (ext?.changes) this.externalEvent(ctx, this.spaceById(space.id)!, after, ext.changes, null)
    for (const child of children) this.create(ctx, { ...child, parent: after.id, space: undefined })
    return this.views([this.itemRow(id)!], ctx.caller, { body: true })[0]!
  }

  private freeSlug(space: string, parent: string | null, from: unknown, explicit: boolean, skip: string | null = null): string {
    const raw = String(from)
      .toLowerCase()
      .normalize("NFKD")
      .replace(/[^a-z0-9]+/g, "-")
      .replace(/^-+|-+$/g, "")
      .slice(0, 48)
      .replace(/-+$/, "")
    if (explicit && !PROJECT_SLUG.test(String(from))) throw new RelayError("invalid_params", "a project slug is lowercase letters, digits and '-', at most 48")
    const base = explicit ? String(from) : raw && PROJECT_SLUG.test(raw) ? raw : "project"
    const taken = (s: string) =>
      !!one(
        this.sql,
        `SELECT 1 FROM obj_items WHERE space = ? AND kind = 'project' AND slug = ? AND ${parent ? "parent = ?" : "parent IS NULL"} AND id IS NOT ?`,
        ...([space, s, ...(parent ? [parent] : []), skip] as SqlValue[]),
      )
    if (!taken(base)) return base
    if (explicit) throw new RelayError("invalid_params", `slug ${base} is taken among its siblings`)
    for (let i = 2; i < 1000; i++) {
      const s = `${base.slice(0, 44)}-${i}`
      if (!taken(s)) return s
    }
    throw new RelayError("invalid_params", "no free slug: pass one")
  }

  private checkParent(kind: ObjKind, parent: ItemRow): void {
    if (kind === "initiative") throw new RelayError("invalid_params", "an initiative has no parent: link projects to it instead")
    if (kind === "project" && parent.kind !== "project") throw new RelayError("invalid_params", "a project's parent is a project")
    if (kind === "issue" && parent.kind === "initiative") throw new RelayError("invalid_params", "an issue's parent is a project or an issue")
  }

  private stateOf(space: Space, id: unknown): ObjState {
    const s = space.st.find((x) => x.id === id)
    if (!s) throw new RelayError("invalid_params", `${String(id)} is no state of ${this.spaceAddress(space)}`)
    return s
  }

  /**
   * validates `set` against an item and returns the row after it; side tables (labels, initiatives) are written by {@link writeSide}.
   * `creating` lets an agent's owner be inherited and skips edit-right checks the caller already passed
   */
  private applyFields(ctx: Ctx, space: Space, role: ObjRole, row: ItemRow, set: Params, creating: boolean): ItemRow {
    const out: ItemRow = { ...row }
    const kind = row.kind
    const only = (k: string, ...kinds: ObjKind[]) => {
      if (!kinds.includes(kind)) throw new RelayError("invalid_params", `${k} is not a field of a ${kind}`)
    }
    const date = (v: unknown, k: string): string | null => {
      if (v === null) return null
      if (typeof v !== "string" || !DATE.test(v) || Number.isNaN(Date.parse(`${v}T00:00:00Z`)))
        throw new RelayError("invalid_params", `${k} is YYYY-MM-DD or null`)
      return v
    }
    for (const [k, v] of Object.entries(set)) {
      if (v === undefined) continue
      switch (k) {
        case "title":
          out.title = str(v, "title", TITLE_CHARS)
          break
        case "body":
          out.body = text(v, "body")
          break
        case "state": {
          only(k, "issue")
          const st = this.stateOf(space, v)
          out.state = st.id
          out.state_cat = st.category
          break
        }
        case "status":
          only(k, "project", "initiative")
          if (!STATUSES.includes(v as ObjStatus)) throw new RelayError("invalid_params", `status is ${STATUSES.join(", ")}`)
          out.status = v as ObjStatus
          out.state_cat = STATUS_CAT[v as ObjStatus]
          break
        case "priority":
          out.priority = priorityOf(v)
          out.prio_rank = prioRank(out.priority)
          break
        case "estimate":
          only(k, "issue")
          if (v !== null && (typeof v !== "number" || !Number.isFinite(v) || v < 0 || v > 1e6))
            throw new RelayError("invalid_params", "estimate is a number 0 to 1000000, or null")
          out.estimate = v as number | null
          break
        case "due":
          only(k, "issue")
          out.due = date(v, k)
          break
        case "start_on":
        case "target_on":
          only(k, "project", "initiative")
          out[k] = date(v, k)
          break
        case "owner": {
          if (ctx.caller.kind === "agent" && v !== row.owner) throw new RelayError("scope_refused", "an agent never sets an owner: owners are humans")
          if (v === null) out.owner = null
          else {
            const id = this.principalInput(ctx, v, "owner")
            const info = this.host.principal(id)!
            if (info.kind !== "human" && info.kind !== "member") throw new RelayError("invalid_params", "an owner is a human, never an agent")
            if (!this.principalRole(id, space)) throw new RelayError("invalid_params", `${info.name} is not a member of ${this.spaceAddress(space)}`)
            out.owner = id
          }
          break
        }
        case "agent": {
          if (v === null) out.agent = null
          else {
            const id = this.principalInput(ctx, v, "agent")
            const info = this.host.principal(id)!
            if (info.kind !== "agent") throw new RelayError("invalid_params", "the agent field names an agent endpoint")
            if (!this.principalRole(id, space)) throw new RelayError("invalid_params", `${info.name} is not a member of ${this.spaceAddress(space)}`)
            out.agent = id
          }
          if (ctx.caller.kind === "agent" && out.agent !== row.agent && out.agent !== null && out.agent !== ctx.caller.principal) {
            if (!this.host.authority(ctx.caller.principal, out.agent))
              throw new RelayError("scope_refused", "an agent sets itself or an agent it has authority over as the agent")
          }
          break
        }
        case "parent":
          only(k, "project", "issue")
          if (!creating) {
            if (v === null) out.parent = null
            else out.parent = this.item(ctx, v, "parent").item.id
          }
          break
        case "cycle":
          only(k, "issue")
          if (v === null) out.cycle = null
          else {
            const c = this.recordRow(ctx, "cycle", v)
            if (c.space !== space.id) throw new RelayError("invalid_params", "the cycle is of another space")
            out.cycle = c.id
          }
          break
        case "milestone":
          only(k, "issue")
          out.milestone = v === null ? null : this.recordRow(ctx, "milestone", v).id
          break
        case "members": {
          only(k, "project")
          if (!Array.isArray(v) || v.length > 256) throw new RelayError("invalid_params", "members is a list of at most 256 principals")
          out.members = JSON.stringify([...new Set(v.map((m) => this.principalInput(ctx, m, "members")))])
          break
        }
        case "labels":
          if (!Array.isArray(v) || v.length > 32) throw new RelayError("invalid_params", "labels is a list of at most 32 labels")
          for (const l of v) this.labelId(space, l)
          break
        case "initiatives":
          only(k, "project")
          if (!Array.isArray(v) || v.length > 64) throw new RelayError("invalid_params", "initiatives is a list of at most 64 initiatives")
          for (const i of v)
            if (this.item(ctx, i, "initiatives").item.kind !== "initiative") throw new RelayError("invalid_params", `${String(i)} is not an initiative`)
          break
        case "rank":
          if (!creating) out.rank = this.rankFor(ctx, out, v)
          break
        case "slug": {
          only(k, "project")
          const parent = !creating && Object.hasOwn(set, "parent") ? (set.parent === null ? null : this.item(ctx, set.parent, "parent").item.id) : out.parent
          out.slug = this.freeSlug(space.id, parent, v, true, row.id)
          break
        }
        case "ext_key": {
          if (v !== null && (typeof v !== "string" || !EXT_KEY.test(v)))
            throw new RelayError("invalid_params", "ext_key is up to 128 of letters, digits and ._:/#-, or null")
          if (v !== null && v !== row.ext_key) {
            const taken = one<{ number: number }>(this.sql, `SELECT number FROM obj_items WHERE space = ? AND ext_key = ? AND id != ?`, space.id, v, row.id)
            if (taken) throw new RelayError("invalid_params", `ext_key ${v} is taken by ${space.key}-${taken.number}`)
          }
          if (role === "guest") throw new RelayError("scope_refused", "a guest sets no ext_key")
          out.ext_key = v as string | null
          break
        }
        case "archived":
          if (typeof v !== "boolean") throw new RelayError("invalid_params", "archived is a boolean")
          out.archived_at = v ? (row.archived_at ?? this.host.now()) : null
          break
        default:
          throw new RelayError("invalid_params", `cannot set ${k}`)
      }
    }
    if (out.milestone !== null) {
      const ms = this.sql.all<RecordRow>(`SELECT * FROM obj_records WHERE id = ? AND type = 'milestone'`, out.milestone)[0]
      const above = out.parent !== row.parent ? (out.parent ? this.itemRow(out.parent) : undefined) : undefined
      const project = out.parent === row.parent ? out.project : above ? (above.kind === "project" ? above.id : above.project) : null
      if (!ms || ms.item !== project) {
        if (Object.hasOwn(set, "milestone")) throw new RelayError("invalid_params", "the milestone belongs to another project than the issue's")
        out.milestone = null
      }
    }
    const now = this.host.now()
    if (out.state_cat !== row.state_cat || creating) {
      const was = creating ? null : row.state_cat
      const is = out.state_cat
      if (is === "started" && was !== "started") out.started_at = out.started_at ?? now
      if (is !== "started" && is !== "completed" && is !== "canceled") out.started_at = null
      out.completed_at = is === "completed" ? (was === "completed" ? row.completed_at : now) : null
      out.canceled_at = is === "canceled" ? (was === "canceled" ? row.canceled_at : now) : null
    }
    this.scan(out.title, out.body)
    return out
  }

  private rankFor(ctx: Ctx, row: ItemRow, v: unknown): string {
    if (!isObj(v)) throw new RelayError("invalid_params", "rank is {before?: item, after?: item}")
    const neighbour = (ref: unknown): ItemRow | null => (ref === undefined || ref === null ? null : this.item(ctx, ref, "rank").item)
    const before = neighbour(v.before)
    const after = neighbour(v.after)
    if (!before && !after) throw new RelayError("invalid_params", "rank names before or after")
    const lo =
      after?.rank ??
      one<{ rank: string }>(
        this.sql,
        `SELECT rank FROM obj_items WHERE space = ? AND rank < ? AND id != ? ORDER BY rank DESC LIMIT 1`,
        row.space,
        before!.rank,
        row.id,
      )?.rank ??
      null
    const hi =
      before?.rank ??
      one<{ rank: string }>(
        this.sql,
        `SELECT rank FROM obj_items WHERE space = ? AND rank > ? AND id != ? ORDER BY rank LIMIT 1`,
        row.space,
        after!.rank,
        row.id,
      )?.rank ??
      null
    return rankBetween(lo, hi === lo ? null : hi)
  }

  private labelId(space: Space, v: unknown): string {
    if (typeof v !== "string") throw new RelayError("invalid_params", "a label is an id or a name")
    const rows = this.sql.all<RecordRow>(`SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL ORDER BY position, id`, space.id)
    const hit = rows.find((r) => r.id === v) ?? rows.find((r) => json<{ name: string }>(r.data, { name: "" }).name.toLowerCase() === v.toLowerCase())
    if (!hit) throw new RelayError("invalid_params", `${v} is no label of ${this.spaceAddress(space)}`)
    return hit.id
  }

  private writeSide(ctx: Ctx, row: ItemRow, set: Params): void {
    const space = this.spaceById(row.space)!
    if (Array.isArray(set.labels)) {
      const ids = [...new Set(set.labels.map((l) => this.labelId(space, l)))]
      this.sql.all(`DELETE FROM obj_item_labels WHERE item = ?`, row.id)
      for (const l of ids) this.sql.all(`INSERT INTO obj_item_labels (item, label, space) VALUES (?, ?, ?)`, row.id, l, row.space)
    }
    if (Array.isArray(set.initiatives)) {
      const ids = [...new Set(set.initiatives.map((i) => this.item(ctx, i, "initiatives").item.id))]
      const unseen = this.initiativesOf(row.id).filter((i) => !this.readable(ctx.caller, i))
      if (new Set([...ids, ...unseen]).size > 64) throw new RelayError("invalid_params", "initiatives is a list of at most 64 initiatives")
      this.sql.all(`DELETE FROM obj_initiative_projects WHERE project = ?`, row.id)
      for (const ini of [...ids, ...unseen]) this.sql.all(`INSERT OR IGNORE INTO obj_initiative_projects (initiative, project) VALUES (?, ?)`, ini, row.id)
    }
  }

  private index(row: ItemRow): void {
    this.sql.all(`DELETE FROM obj_terms WHERE item = ?`, row.id)
    const title = new Set(termsOf(row.title))
    const body = termsOf(row.body).filter((t) => !title.has(t))
    for (const [terms, flag] of [
      [[...title], 1],
      [body, 0],
    ] as const)
      if (terms.length)
        this.sql.all(`INSERT INTO obj_terms (space, term, item, title) SELECT ?, value, ?, ? FROM json_each(?)`, row.space, row.id, flag, JSON.stringify(terms))
  }

  private bumpAncestors(path: string, self: string, delta: Counters): void {
    if (delta.every((x) => x === 0)) return
    const above = pathIds(path).filter((id) => id !== self)
    if (!above.length) return
    this.sql.all(
      `UPDATE obj_items SET r_issues = r_issues + ?, r_completed = r_completed + ?, r_started = r_started + ?, r_canceled = r_canceled + ?,
       p_total = p_total + ?, p_completed = p_completed + ?, p_started = p_started + ?, p_canceled = p_canceled + ?
       WHERE id IN (SELECT value FROM json_each(?))`,
      ...delta,
      JSON.stringify(above),
    )
  }

  private sub(target: string, principal: string, space: string): void {
    this.sql.all(`INSERT OR IGNORE INTO obj_subs (target, principal, space, at) VALUES (?, ?, ?, ?)`, target, principal, space, this.host.now())
  }

  private update(ctx: Ctx, p: Params): ObjItemView {
    const { item, space, role } = this.item(ctx, p.item)
    if (!isObj(p.set)) throw new RelayError("invalid_params", "set is an object")
    if (p.if_version !== undefined && p.if_version !== item.version)
      throw new RelayError("conflict" as RelayError["code"], `${this.shortId(space, item)} changed: it is at version ${item.version}`, undefined, {
        version: item.version,
      })
    this.mustEdit(ctx, role, space, item)
    this.maintain(ctx, space)
    this.write(ctx, space, role, this.itemRow(item.id)!, p.set)
    return this.views([this.itemRow(item.id)!], ctx.caller, { body: true })[0]!
  }

  /** applies `set` to an item and records its events */
  private write(ctx: Ctx, space: Space, role: ObjRole, item: ItemRow, given: Params, options: { actor?: string; skipStateWake?: boolean } = {}): ItemRow {
    const { set, external } = this.itemExternal(given)
    const after = this.applyFields(ctx, space, role, item, set, false)
    if (after.agent !== item.agent && item.agent) after.last_agent = item.agent
    const changes: Record<string, { from: unknown; to: unknown }> = {}
    for (const k of Object.keys(set)) {
      if (k === "labels" || k === "initiatives") {
        const before = k === "labels" ? (this.labelsOf([item.id]).get(item.id) ?? []) : this.initiativesOf(item.id).filter((i) => this.readable(ctx.caller, i))
        const after =
          k === "initiatives" && Array.isArray(set[k]) ? [...new Set((set[k] as unknown[]).map((i) => this.item(ctx, i, "initiatives").item.id))] : set[k]
        changes[k] = { from: before, to: after }
      }
    }
    if (after.parent !== item.parent) this.move(ctx, space, item, after, set)
    const cols: (keyof ItemRow)[] = []
    for (const k of Object.keys(after) as (keyof ItemRow)[]) {
      if (after[k] !== item[k]) cols.push(k)
    }
    for (const k of cols) {
      if (
        ["prio_rank", "state_cat", "started_at", "completed_at", "canceled_at", "path", "depth", "project", "version", "updated_at", "last_agent"].includes(k)
      )
        continue
      changes[k === "archived_at" ? "archived" : k] = {
        from: k === "archived_at" ? item.archived_at !== null : item[k],
        to: k === "archived_at" ? after.archived_at !== null : after[k],
      }
    }
    const ext =
      external || (after.ext_key !== null && item.ext_key === null)
        ? this.planExternal(space, "item", item.id, external ?? new Map(), after.ext_key === null ? 0 : 1)
        : null
    checkReviewWrite(space.set.review, after)
    protectCompleted(space.set.review, item, !!(changes.title || changes.body))
    if (!Object.keys(changes).length && !ext?.changes) return item
    const approved = requireApproval(space.set.review, item, after.state_cat, given, () => this.approval(space, item))
    if (changes.owner || changes.agent) {
      after.review_contributors = JSON.stringify(addContributors(this.host, json(item.review_contributors, []), after, { before: item }))
      cols.push("review_contributors")
    }
    const now = this.host.now()
    after.updated_at = now
    after.version = item.version + 1
    const write = [...new Set([...cols.filter((c) => c !== "path" && c !== "depth" && c !== "project"), "updated_at", "version"] as (keyof ItemRow)[])]
    this.sql.all(`UPDATE obj_items SET ${write.map((c) => `${c} = ?`).join(", ")} WHERE id = ?`, ...write.map((c) => after[c] as SqlValue), item.id)
    this.writeSide(ctx, after, set)
    ext?.apply()
    if (changes.title || changes.body) this.index(after)
    const fresh = this.itemRow(item.id)!
    this.bumpAncestors(fresh.path, fresh.id, add(contribution(fresh), contribution(item), -1))
    if (fresh.cycle && fresh.kind === "issue") {
      const today = todayIn(space.timezone, now)
      if (fresh.cycle !== item.cycle) this.noteCycleAdd(fresh.cycle, fresh.estimate ?? 1, today)
      else this.noteCycleAdd(fresh.cycle, (fresh.estimate ?? 1) - (item.estimate ?? 1), today)
    }
    for (const k of ["owner", "agent"] as const) if (changes[k] && after[k]) this.sub(item.id, after[k]!, space.id)
    const sp = () => this.spaceById(space.id)!
    const by = options.actor ?? ctx.caller.principal
    const pick = (keys: string[]) => {
      const o: typeof changes = {}
      for (const k of keys) if (changes[k]) o[k] = changes[k]!
      return Object.keys(o).length ? o : null
    }
    const st = pick(["state", "status"])
    let sentBack = false
    if (st) {
      const to = after.kind === "issue" ? this.stateOf(space, after.state).name : after.status
      this.event(ctx, sp(), fresh, "state", st, null, `moved to ${to}`, by)
      const wasHuman = item.state_cat === "completed" || (item.kind === "issue" && space.st.find((x) => x.id === item.state)?.needs_human === true)
      sentBack = wasHuman && (fresh.state_cat === "unstarted" || fresh.state_cat === "started") && ctx.caller.kind !== "agent"
    }
    const asg = pick(["owner", "agent"])
    if (asg)
      this.event(
        ctx,
        sp(),
        fresh,
        "assigned",
        asg,
        null,
        Object.entries(asg)
          .map(([k, c]) => `${k} ${c.to ? this.nameOf(c.to as string) : "cleared"}`)
          .join(", "),
        by,
      )
    if (changes.parent)
      this.event(ctx, sp(), fresh, "moved", { parent: changes.parent }, null, `moved under ${after.parent ? this.shortOf(after.parent) : "the top"}`, by)
    if (changes.archived)
      this.event(
        ctx,
        sp(),
        fresh,
        after.archived_at ? "archived" : "unarchived",
        { archived: changes.archived },
        null,
        after.archived_at ? "archived" : "unarchived",
        by,
      )
    const rest = pick(Object.keys(changes).filter((k) => !["state", "status", "owner", "agent", "parent", "archived"].includes(k)))
    if (rest) this.event(ctx, sp(), fresh, "updated", rest, null, `changed ${Object.keys(rest).join(", ")}`, by)
    if (ext?.changes) this.externalEvent(ctx, sp(), fresh, ext.changes, null, by)
    if (approved) {
      const used = one<ReviewRow>(
        this.sql,
        "UPDATE obj_reviews SET used_version = ? WHERE id = ? AND state = 'approved' AND used_version IS NULL RETURNING *",
        fresh.version,
        approved,
      )
      if (!used) throw new RelayError("unavailable", "approval changed during completion")
      this.reviewChange(ctx, space, fresh, { ...used, used_version: null }, used)
    } else if (changes.title || changes.body || asg || st) this.reconcileItem(ctx, space, fresh)
    if (fresh.parent && reviewChildAdded(item, fresh)) this.childAdded(ctx, space, fresh.parent)
    if (sentBack && !options.skipStateWake) this.implicitWake(ctx, sp(), fresh, "sent_back")
    return fresh
  }

  private shortOf(id: string): string {
    const r = one<{ key: string; number: number }>(this.sql, `SELECT s.key, i.number FROM obj_items i JOIN obj_spaces s ON s.id = i.space WHERE i.id = ?`, id)
    return r ? `${r.key}-${r.number}` : id
  }

  private nameOf(principal: string): string {
    const p = this.host.principal(principal)
    return p?.address ?? p?.name ?? principal
  }

  /** reparents an item: refuses cycles and depth, rewrites its subtree's paths and moves its rollup between the ancestor chains */
  private move(ctx: Ctx, space: Space, item: ItemRow, after: ItemRow, set: Params): void {
    let parent: ItemRow | null = null
    if (after.parent) {
      parent = this.itemRow(after.parent)!
      if (parent.space !== space.id) throw new RelayError("invalid_params", "a parent is in the same space")
      this.checkParent(item.kind, parent)
      if (pathIds(parent.path).includes(item.id)) throw new RelayError("invalid_params", "an item cannot move under itself or its descendants")
      if (ctx.caller.kind === "agent") {
        const role = this.roleOf(ctx.caller, space)!
        if (!this.canEdit(ctx, role, space, parent)) throw new RelayError("scope_refused", "an agent moves items only under items it works on")
      }
    }
    const newPath = `${parent ? parent.path : "/"}${item.id}/`
    const delta = (parent ? parent.depth + 1 : 0) - item.depth
    const deepest = one<{ d: number }>(
      this.sql,
      `SELECT MAX(depth) AS d FROM obj_items WHERE space = ? AND path >= ? AND path < ?`,
      space.id,
      item.path,
      prefixEnd(item.path),
    )!.d
    if (deepest + delta >= this.limits.objDepthMax) throw new RelayError("invalid_params", `objDepthMax: items nest at most ${this.limits.objDepthMax} deep`)
    const subtree = add(contribution(item), countersOf(item))
    this.bumpAncestors(item.path, item.id, subtree.map((x) => -x) as Counters)
    for (;;) {
      const done = this.sql.all(
        `UPDATE obj_items SET path = ? || substr(path, ?), depth = depth + ?
         WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ? LIMIT ?) RETURNING id`,
        newPath,
        item.path.length + 1,
        delta,
        space.id,
        item.path,
        prefixEnd(item.path),
        RELEASE_PAGE,
      )
      if (done.length < RELEASE_PAGE) break
    }
    this.bumpAncestors(newPath, item.id, subtree)
    if (item.kind === "issue") {
      const project = parent ? (parent.kind === "project" ? parent.id : parent.project) : null
      if (project !== item.project) {
        const now = this.host.now()
        for (;;) {
          const cleared = this.sql.all<ItemRow>(
            `SELECT * FROM obj_items WHERE space = ? AND path >= ? AND path < ? AND id != ? AND milestone IS NOT NULL ORDER BY id LIMIT ?`,
            space.id,
            newPath,
            prefixEnd(newPath),
            item.id,
            RELEASE_PAGE,
          )
          for (const row of cleared) {
            this.sql.all(`UPDATE obj_items SET milestone = NULL, updated_at = ?, version = version + 1 WHERE id = ?`, now, row.id)
            this.event(
              ctx,
              space,
              { ...row, milestone: null, version: row.version + 1, updated_at: now },
              "updated",
              { milestone: { from: row.milestone, to: null } },
              null,
              "changed milestone",
            )
          }
          if (cleared.length < RELEASE_PAGE) break
        }
        for (;;) {
          const done = this.sql.all(
            `UPDATE obj_items SET project = ?, milestone = NULL WHERE id IN (SELECT id FROM obj_items WHERE space = ? AND path >= ? AND path < ?
             AND (project IS NOT ? OR milestone IS NOT NULL) LIMIT ?) RETURNING id`,
            project,
            space.id,
            newPath,
            prefixEnd(newPath),
            project,
            RELEASE_PAGE,
          )
          if (done.length < RELEASE_PAGE) break
        }
      }
      after.project = project
      if (project !== item.project && !Object.hasOwn(set, "milestone")) after.milestone = null
    }
    after.path = newPath
    after.depth = item.depth + delta
    if (item.kind === "project" && item.slug && !Object.hasOwn(set, "slug")) after.slug = this.freeSlug(space.id, after.parent, item.slug, false, item.id)
  }

  private claim(ctx: Ctx, p: Params): ObjItemView {
    if (ctx.caller.kind !== "agent") throw new RelayError("invalid_params", "only an agent claims: a human sets the agent field")
    const { item, space, role } = this.item(ctx, p.item)
    if (role === "guest" || ctx.caller.readOnly) throw new RelayError("scope_refused", "a guest claims nothing")
    const me = ctx.caller.principal
    if (p.release === true) {
      if (item.agent !== me) throw new RelayError("invalid_params", `${this.shortId(space, item)} is not claimed by you`)
      this.write(ctx, space, "admin", item, { agent: null })
    } else if (item.agent !== me) {
      if (item.agent !== null && !(p.steal === true && this.canEdit(ctx, role, space, item)))
        throw new RelayError("scope_refused", `${this.shortId(space, item)} is claimed by ${this.nameOf(item.agent)}`)
      this.write(ctx, space, "admin", item, { agent: me })
    }
    return this.views([this.itemRow(item.id)!], ctx.caller, { body: true })[0]!
  }

  private releaseCall(ctx: Ctx, p: Params): { moved: number } {
    const agent = this.principalInput(ctx, p.agent, "agent")
    const me = ctx.caller.principal
    if (!ctx.caller.steward && agent !== me && !(ctx.caller.kind === "agent" && this.host.authority(me, agent)))
      throw new RelayError("scope_refused", "only the agent itself, an agent above it or the human releases its items")
    const to = p.to ?? "parent"
    let target: string | null | "parent"
    if (to === "parent") target = "parent"
    else if (to === "none") target = null
    else target = this.principalInput(ctx, to, "to")
    return { moved: this.release(agent, target, ctx) }
  }

  /**
   * hands every open item an agent works on to its spawn parent (or `to`), in pages so no statement reads more than a page; also run by the
   * host when the endpoint is retired, inside its transaction (`inTx`)
   */
  release(agent: string, to: string | null | "parent" = "parent", outer?: Ctx | true): number {
    const inTx = outer === true
    const ctx: Ctx = outer && outer !== true ? outer : { caller: { principal: "system", kind: "human", steward: true }, events: [], deliveries: [], inTx: inTx }
    const above = to === "parent" ? (this.host.ancestors(agent)[0] ?? null) : null
    const parent = to === "parent" ? (above && this.host.principal(above)?.kind === "agent" ? above : null) : to
    if (to !== "parent" && parent !== null && this.host.principal(parent)?.kind !== "agent")
      throw new RelayError("invalid_params", "items are handed to an agent")
    const run = () => {
      let moved = 0
      let after = ""
      for (;;) {
        const rows = this.sql.all<ItemRow>(
          `SELECT * FROM obj_items WHERE agent = ? AND id > ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL ORDER BY id LIMIT ?`,
          agent,
          after,
          RELEASE_PAGE,
        )
        for (const row of rows) {
          const space = this.spaceById(row.space)!
          const next = parent && this.principalRole(parent, space) ? parent : null
          if (next === row.agent) continue
          const fresh = { ...row, agent: next, last_agent: row.agent, updated_at: this.host.now(), version: row.version + 1 }
          this.sql.all(
            `UPDATE obj_items SET agent = ?, last_agent = ?, updated_at = ?, version = ? WHERE id = ?`,
            next,
            row.agent,
            fresh.updated_at,
            fresh.version,
            row.id,
          )
          this.saveContributors(fresh, addContributors(this.host, json(row.review_contributors, []), fresh, { before: row }))
          this.reconcileItem(ctx, space, fresh)
          if (next) this.sub(row.id, next, space.id)
          this.event(
            ctx,
            space,
            fresh,
            "assigned",
            { agent: { from: agent, to: next } },
            null,
            `handed back to ${next ? this.nameOf(next) : "no agent"}`,
            ctx.caller.principal,
          )
          moved++
        }
        if (rows.length < RELEASE_PAGE) break
        after = rows.at(-1)!.id
      }
      return moved
    }
    if (outer && outer !== true) return run()
    if (inTx) {
      const n = run()
      this.deliver(ctx)
      this.emit(ctx)
      return n
    }
    const n = this.tx(() => {
      const moved = run()
      this.deliver(ctx)
      return moved
    })
    this.emit(ctx)
    return n
  }

  /**
   * maps a spawn grant's objective onto the endpoint that spent it, with the granter's rights, inside the claim's transaction: without `kind`
   * the item is handed to the endpoint, with it a child of `item` (or of the granter's own objective) is created for it, in a savepoint of the
   * host's transaction: any failure rolls back the mapping alone and answers null, so the claim goes on. Never throws
   */
  mapObjective(
    granter: ObjCaller,
    endpoint: string,
    spec: { item?: string; kind?: "issue" | "project"; brief?: string },
    title: string,
    granterItem: string | null,
  ): { item: string; short_id: string; address: string } | null {
    const ctx: Ctx = { caller: granter, events: [], deliveries: [], inTx: true }
    try {
      return this.tx(() => {
        const out = this.mapInto(ctx, endpoint, spec, title, granterItem)
        this.deliver(ctx)
        return out
      })
    } catch {
      ctx.events.length = 0
      ctx.deliveries.length = 0
      ctx.chats = []
      ctx.chatsEnded = []
      ctx.chatMessages = []
      return null
    } finally {
      this.emit(ctx)
    }
  }

  /** One authenticated bridge or provider spend with principals resolved in this home. */
  mapGrantReceipt(scope: string, opId: string, caller: ObjCaller, input: GrantInputs): GrantAnswer {
    const spent = Number(/^g_(0|[1-9]\d*)_[0-9a-f]{32}$/.exec(opId)?.[1])
    if (!Number.isSafeInteger(spent) || !wellFormed(input)) throw new RelayError("invalid_params", "invalid grant spend")
    const expires = spent + IDEMPOTENCY_MS
    const { from, from_holder, child, child_holder, objective, title, granter_item } = input
    const inputs = JSON.stringify([from, from_holder, child, child_holder, objective.item, objective.kind, objective.brief, title, granter_item])
    const ctx: Ctx = { caller, events: [], deliveries: [], inTx: true }
    const result = this.tx<GrantAnswer>(() => {
      this.checkWriter()
      const reserved = one(
        this.sql,
        `INSERT INTO obj_grant_receipts (scope, op_id, inputs, answer, expires_at) VALUES (?, ?, ?, '{}', ?)
         ON CONFLICT (scope, op_id) DO NOTHING RETURNING op_id`,
        scope,
        opId,
        inputs,
        expires,
      )
      const now = this.host.now()
      if (spent > now + 300_000) throw new RelayError("invalid_params", "grant spend is in the future")
      this.sql.all(`DELETE FROM obj_grant_receipts WHERE expires_at <= ?`, now)
      if (expires <= now) return { mapping: null }
      if (!reserved) {
        const seen = one<{ inputs: string; answer: string }>(
          this.sql,
          `SELECT inputs, answer FROM obj_grant_receipts WHERE scope = ? AND op_id = ?`,
          scope,
          opId,
        )!
        if (inputs !== seen.inputs) throw new RelayError("invalid_params", "op_id was already used for a different grant")
        const answer = JSON.parse(seen.answer) as GrantAnswer
        if (!answer.mapping) return answer
        const space = this.itemRow(answer.mapping.item)?.space
        return space && this.sees(caller, space) && this.sees({ principal: child, kind: "agent", steward: false }, space) ? answer : { mapping: null }
      }
      let answer: GrantAnswer = { mapping: null }
      try {
        const mapping = this.tx(() => {
          const mapped = this.mapInto(ctx, child, objective, title, granter_item ?? null)
          if (!mapped) throw new RelayError("scope_refused", "grant did not map")
          return mapped
        })
        answer = { endpoint: child, mapping }
      } catch (error) {
        if (!(error instanceof RelayError) || error.code === "unavailable") throw error
      }
      this.sql.all(`UPDATE obj_grant_receipts SET answer = ? WHERE scope = ? AND op_id = ?`, JSON.stringify(answer), scope, opId)
      if (answer.mapping) this.deliver(ctx)
      return answer
    })
    if (result.mapping) this.emit(ctx)
    return result
  }

  private mapInto(
    ctx: Ctx,
    endpoint: string,
    spec: { item?: string; kind?: "issue" | "project"; brief?: string },
    title: string,
    granterItem: string | null,
  ): { item: string; short_id: string; address: string } | null {
    {
      let row: ItemRow
      const target = spec.item ?? (spec.kind && granterItem && this.objectiveOpen(granterItem, ctx.caller.principal) ? granterItem : null)
      if (!target) return null
      const found = this.item(ctx, target)
      if (!found.space.set.fleet || found.space.archived_at !== null) return null
      if (!this.canEdit(ctx, found.role, found.space, found.item)) return null
      if (spec.kind) this.checkParent(spec.kind, found.item)
      if (spec.kind) {
        const made = this.create(ctx, {
          parent: found.item.id,
          kind: spec.kind,
          title: cut(title, 256) || "worker",
          ...(spec.brief ? { body: spec.brief } : {}),
          agent: endpoint,
        })
        row = this.itemRow(made.id)!
      } else row = this.write(ctx, found.space, found.role, found.item, { agent: endpoint })
      const space = this.spaceById(row.space)!
      return { item: row.id, short_id: this.shortId(space, row), address: this.itemAddress(space, row, space.key) }
    }
  }

  /** whether a reference names an item, space, chat, record or workflow state of this home */
  hasRef(ref: string): boolean {
    if (ref.startsWith("obj_")) return !!this.itemRow(ref)
    if (ref.startsWith("spc_")) return !!one(this.sql, `SELECT 1 FROM obj_spaces WHERE id = ?`, ref)
    if (ref.startsWith("chat_")) return !!one(this.sql, `SELECT 1 FROM obj_chats WHERE id = ?`, ref)
    const table = RECORD_TABLES.find(([prefix]) => ref.startsWith(prefix))?.[1]
    if (table) return !!one(this.sql, `SELECT 1 FROM ${table} WHERE id = ?`, ref)
    if (ref.startsWith("st_"))
      return this.sql
        .all<{ states: string }>(`SELECT states FROM obj_spaces`)
        .some((r) => (JSON.parse(r.states) as { id?: unknown }[]).some((s) => s.id === ref))
    if (SHORT_ID.test(ref)) return !!this.byShortId(ref)
    return false
  }

  /** whether a space key is one of this home's */
  hasKey(key: string): boolean {
    return !!one(this.sql, `SELECT 1 FROM obj_spaces WHERE key = ?`, key)
  }

  /** whether an endpoint is still the agent of the open item a grant mapped it to */
  objectiveOpen(item: string, endpoint: string): boolean {
    return !!one(
      this.sql,
      `SELECT 1 FROM obj_items WHERE id = ? AND agent = ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL`,
      item,
      endpoint,
    )
  }

  // ---------------------------------------------------------------- reading items

  private labelsOf(ids: string[]): Map<string, string[]> {
    const out = new Map<string, string[]>()
    if (!ids.length) return out
    for (const r of this.sql.all<{ item: string; label: string }>(
      `SELECT item, label FROM obj_item_labels WHERE item IN (SELECT value FROM json_each(?)) ORDER BY label`,
      JSON.stringify(ids),
    ))
      out.set(r.item, [...(out.get(r.item) ?? []), r.label])
    return out
  }

  private initiativesOf(project: string): string[] {
    return this.sql
      .all<{ initiative: string }>(`SELECT initiative FROM obj_initiative_projects WHERE project = ? ORDER BY initiative`, project)
      .map((r) => r.initiative)
  }

  /** the stored external entries of targets of one kind, by target; states also by space, since their ids repeat across spaces */
  private externalRows(targets: string[], kind: string, space: string | null = null): Map<string, ExtRow[]> {
    const out = new Map<string, ExtRow[]>()
    if (!targets.length) return out
    const rows = this.sql.all<ExtRow>(
      `SELECT * FROM obj_external WHERE target IN (SELECT value FROM json_each(?)) AND kind = ?${space === null ? "" : " AND space = ?"} ORDER BY system`,
      JSON.stringify(targets),
      kind,
      ...(space === null ? [] : [space]),
    )
    for (const r of rows) out.set(r.target, [...(out.get(r.target) ?? []), r])
    return out
  }

  /** views of records of one kind with their `external` */
  private withExternal<T extends { id: string }>(views: T[], kind: string, space: string | null = null): (T & { external: ObjExternalMap })[] {
    const rows = this.externalRows(
      views.map((v) => v.id),
      kind,
      space,
    )
    return views.map((v) => ({ ...v, external: externalMap(rows.get(v.id) ?? []) }))
  }

  /**
   * checks a change of a target's external entries and answers it as event changes (null when nothing changes) with the writes to apply.
   * `keys` counts the target's ext_key after the change toward the limit of systems
   */
  private planExternal(
    space: Space,
    kind: string,
    target: string,
    input: Map<string, ExtInput | null>,
    keys: number,
  ): { changes: { from: ObjExternalMap; to: ObjExternalMap } | null; apply: () => void } {
    for (const e of input.values()) if (e?.url) this.scan(e.url)
    const current = new Map((this.externalRows([target], kind, space.id).get(target) ?? []).map((r) => [r.system, r]))
    const next = new Map(current)
    for (const [system, e] of input) {
      if (e === null) next.delete(system)
      else
        next.set(system, {
          space: space.id,
          target,
          kind,
          system,
          ext_id: e.id,
          url: e.url,
          synced_version: e.synced_version,
          synced_at: e.synced_at,
        })
    }
    if (next.size + keys > EXTERNAL_MAX) throw new RelayError("invalid_params", `external names at most ${EXTERNAL_MAX} systems`)
    const from: ObjExternalMap = {}
    const to: ObjExternalMap = {}
    const writes: (() => void)[] = []
    for (const system of input.keys()) {
      const was = current.get(system)
      const is = next.get(system)
      if (JSON.stringify(was ? extEntry(was) : null) === JSON.stringify(is ? extEntry(is) : null)) continue
      if (is && is.ext_id !== was?.ext_id) {
        const taken = one<{ target: string; kind: string }>(
          this.sql,
          `SELECT target, kind FROM obj_external WHERE system = ? AND ext_id = ? AND space = ? AND kind = ? AND target != ?`,
          system,
          is.ext_id,
          space.id,
          kind,
          target,
        )
        if (taken)
          throw new RelayError(
            "invalid_params",
            `external ${system}:${is.ext_id} is taken by ${taken.kind === "item" ? this.shortOf(taken.target) : `${taken.kind} ${taken.target}`}`,
          )
      }
      if (was) from[system] = extEntry(was)
      if (is) to[system] = extEntry(is)
      writes.push(() => {
        this.sql.all(`DELETE FROM obj_external WHERE space = ? AND target = ? AND system = ?`, space.id, target, system)
        if (is)
          this.sql.all(
            `INSERT INTO obj_external (space, target, kind, system, ext_id, url, synced_version, synced_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)`,
            space.id,
            target,
            kind,
            system,
            is.ext_id,
            is.url,
            is.synced_version,
            is.synced_at,
          )
      })
    }
    return {
      changes: writes.length ? { from: sortedExternal(from), to: sortedExternal(to) } : null,
      apply: () => {
        for (const w of writes) w()
      },
    }
  }

  /** splits `external` off an item's fields, with its `key` entry moved to `ext_key` */
  private itemExternal(set: Params): { set: Params; external: Map<string, ExtInput | null> | null } {
    if (set.external === undefined) return { set, external: null }
    const { external: raw, ...rest } = set
    const external = externalInput(raw, true)
    if (external.has("key")) {
      const key = external.get("key")?.id ?? null
      if (rest.ext_key !== undefined && rest.ext_key !== key) throw new RelayError("invalid_params", "ext_key and external.key differ")
      rest.ext_key = key
      external.delete("key")
    }
    return { set: rest, external }
  }

  private externalEvent(
    ctx: Ctx,
    space: Space,
    item: ItemRow | null,
    changes: { from: ObjExternalMap; to: ObjExternalMap },
    record: ObjEvent["record"],
    by?: string,
  ) {
    const systems = [...new Set([...Object.keys(changes.from), ...Object.keys(changes.to)])].sort()
    this.event(ctx, space, item, "external", { external: changes }, record, `changed external ${systems.join(", ")}${record ? ` of ${record.type}` : ""}`, by)
  }

  /** item views for rows the caller can see, with their counts read once per page */
  views(rows: ItemRow[], caller: ObjCaller, opts: { body: boolean; reviews?: boolean }): ObjItemView[] {
    if (!rows.length) return []
    const external = this.externalRows(
      rows.map((r) => r.id),
      "item",
    )
    const ids = JSON.stringify(rows.map((r) => r.id))
    const count = (query: string): Map<string, number> => new Map(this.sql.all<{ k: string; n: number }>(query, ids).map((r) => [r.k, r.n]))
    const subs = count(`SELECT target AS k, COUNT(*) AS n FROM obj_subs WHERE target IN (SELECT value FROM json_each(?)) GROUP BY target`)
    const mine = new Set(
      this.sql
        .all<{ target: string }>(`SELECT target FROM obj_subs WHERE principal = ? AND target IN (SELECT value FROM json_each(?))`, caller.principal, ids)
        .map((r) => r.target),
    )
    const comments = count(
      `SELECT item AS k, COUNT(*) AS n FROM obj_comments WHERE item IN (SELECT value FROM json_each(?)) AND deleted_at IS NULL GROUP BY item`,
    )
    const reviews = opts.reviews ? { links: this.reviewLinks(ids), latest: this.latestReviews(ids) } : null
    const links = reviews
      ? null
      : count(`SELECT item AS k, COUNT(*) AS n FROM obj_links WHERE item IN (SELECT value FROM json_each(?)) AND removed_at IS NULL GROUP BY item`)
    const relSrc = count(`SELECT src AS k, COUNT(*) AS n FROM obj_relations WHERE src IN (SELECT value FROM json_each(?)) AND removed_at IS NULL GROUP BY src`)
    const relDst = count(`SELECT dst AS k, COUNT(*) AS n FROM obj_relations WHERE dst IN (SELECT value FROM json_each(?)) AND removed_at IS NULL GROUP BY dst`)
    const blocked = new Set(
      this.sql
        .all<{ dst: string }>(
          `SELECT DISTINCT r.dst FROM obj_relations r JOIN obj_items s ON s.id = r.src
           WHERE r.dst IN (SELECT value FROM json_each(?)) AND r.type = 'blocks' AND r.removed_at IS NULL AND s.state_cat NOT IN ('completed', 'canceled') AND s.archived_at IS NULL`,
          ids,
        )
        .map((r) => r.dst),
    )
    const labels = this.labelsOf(rows.map((r) => r.id))
    const spaces = new Map<string, Space>()
    const spaceOf = (id: string) => {
      let s = spaces.get(id)
      if (!s) {
        s = this.spaceById(id)!
        spaces.set(id, s)
      }
      return s
    }
    const now = this.host.now()
    return rows.map((r) => {
      const space = spaceOf(r.space)
      const today = todayIn(space.timezone, now)
      const done = DONE.has(r.state_cat)
      const deadline = r.kind === "issue" ? r.due : r.target_on
      let rollup: ObjRollup | null = r.kind === "issue" && r.r_issues === 0 ? null : rollupOf(countersOf(r))
      let health = r.health
      let healthAt = r.health_at
      const materialLinks = reviews?.links.get(r.id)
      const view: ObjItemView = {
        id: r.id,
        kind: r.kind,
        space: this.spaceAddress(space),
        number: r.number,
        short_id: this.shortId(space, r),
        address: this.itemAddress(space, r, space.key),
        slug: r.slug,
        title: r.title,
        state: r.state,
        status: r.status,
        state_category: r.state_cat,
        priority: r.priority,
        estimate: r.estimate,
        due: r.due,
        start_on: r.start_on,
        target_on: r.target_on,
        labels: labels.get(r.id) ?? [],
        owner: r.owner,
        agent: r.agent,
        parent: r.parent,
        project: r.project,
        cycle: r.cycle,
        milestone: r.milestone,
        rank: r.rank,
        ext_key: r.ext_key,
        external: externalMap(external.get(r.id) ?? [], r.ext_key),
        last_agent: r.last_agent,
        health: null,
        health_at: null,
        health_stale: false,
        overdue: !done && r.archived_at === null && deadline !== null && deadline < today,
        rollup: null,
        subscribers: subs.get(r.id) ?? 0,
        subscribed: mine.has(r.id),
        blocked: blocked.has(r.id),
        relations_count: (relSrc.get(r.id) ?? 0) + (relDst.get(r.id) ?? 0),
        comments_count: comments.get(r.id) ?? 0,
        links_count: materialLinks?.length ?? links?.get(r.id) ?? 0,
        creator: r.creator,
        created_at: iso(r.created_at)!,
        updated_at: iso(r.updated_at)!,
        started_at: iso(r.started_at),
        completed_at: iso(r.completed_at),
        canceled_at: iso(r.canceled_at),
        archived_at: iso(r.archived_at),
        version: r.version,
      }
      if (reviews) {
        view.review = { mode: space.set.review?.mode ?? "none", material: reviewMaterial(r, materialLinks ?? []), latest: reviews.latest.get(r.id) ?? null }
      }
      if (opts.body) view.body = r.body
      else view.excerpt = cut(r.body, 200)
      if (r.kind === "project") {
        view.members = json<string[]>(r.members, [])
        view.initiatives = this.initiativesOf(r.id).filter((id) => this.readable(caller, id))
      }
      if (r.kind === "initiative") {
        const ini = this.initiativeRollup(r, caller)
        rollup = ini.rollup
        view.projects = ini.visible
        view.hidden_projects = ini.hidden
        if (ini.truncated) view.projects_truncated = true
        if (ini.health && (healthAt === null || (ini.healthAt !== null && ini.healthAt >= healthAt))) {
          health = ini.health
          healthAt = ini.healthAt
        }
      }
      view.rollup = rollup
      view.health = health
      view.health_at = iso(healthAt)
      view.health_stale = healthAt !== null && healthAt < now - space.set.update_stale_days * 86_400_000
      return view
    })
  }

  /**
   * an initiative's rollup over every linked project but those under another linked one: one pass over the links, each checked against the
   * ancestors on its path, so the work is linear in the links. The visible projects are listed up to a page
   */
  private initiativeRollup(
    r: ItemRow,
    caller: ObjCaller,
  ): { rollup: ObjRollup; visible: string[]; hidden: number; truncated: boolean; health: ObjHealth | null; healthAt: number | null } {
    const linked = new Map<string, ItemRow>()
    let after = ""
    for (;;) {
      const page = this.sql.all<ItemRow>(
        `SELECT p.* FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project WHERE ip.initiative = ? AND p.id > ? ORDER BY p.id LIMIT 1000`,
        r.id,
        after,
      )
      for (const p of page) linked.set(p.id, p)
      if (page.length < 1000) break
      after = page.at(-1)!.id
    }
    const seen = new Set(this.visibleSpaces(caller, true).map((v) => v.space.id))
    let sum = ZERO
    const visible: string[] = []
    let hidden = 0
    let health: ObjHealth | null = null
    let healthAt: number | null = null
    const rank: Record<ObjHealth, number> = { off_track: 0, at_risk: 1, on_track: 2 }
    for (const p of linked.values()) {
      if (!pathIds(p.path).some((id) => id !== p.id && linked.has(id))) sum = add(sum, countersOf(p))
      if (!seen.has(p.space)) {
        hidden++
        continue
      }
      if (visible.length < INITIATIVE_PROJECTS_SHOWN) visible.push(p.id)
      if (p.health && (health === null || rank[p.health] < rank[health])) health = p.health
      if (p.health_at && (healthAt === null || p.health_at > healthAt)) healthAt = p.health_at
    }
    return { rollup: rollupOf(sum), visible, hidden, truncated: linked.size - hidden > visible.length, health, healthAt }
  }

  private get(ctx: Ctx, p: Params): unknown {
    if (p.view === "decision") return this.context(ctx, { item: p.item, reviews: p.reviews })
    if (p.view !== undefined) throw new RelayError("invalid_params", "view is decision")
    const { item, space } = this.item(ctx, p.item)
    this.maintain(ctx, space)
    const view = this.views([this.itemRow(item.id)!], ctx.caller, { body: true, reviews: p.reviews === true })[0]! as ObjItemView & Params
    const include = p.include === undefined ? [] : p.include
    if (!Array.isArray(include) || include.some((x) => !INCLUDES.has(x as string)))
      throw new RelayError("invalid_params", `include is a list of ${[...INCLUDES].join(", ")}`)
    const principals = new Set<string | null>([view.owner, view.agent, view.creator, ...(view.members ?? [])])
    principals.add(view.review?.latest?.reviewer ?? null).add(view.review?.latest?.requested_by ?? null)
    for (const inc of include as string[]) {
      if (inc === "children") {
        const page = this.items(ctx, {
          space: space.id,
          reviews: p.reviews,
          filter: { field: "parent", op: "eq", value: item.id },
          sort: [{ field: "rank", dir: "asc" }],
        }) as {
          items: ObjItemView[]
          cursor: string | null
        }
        view.children = page
        for (const c of page.items)
          principals
            .add(c.owner)
            .add(c.agent)
            .add(c.review?.latest?.reviewer ?? null)
            .add(c.review?.latest?.requested_by ?? null)
      } else {
        const type = inc === "comments" ? "comment" : inc === "relations" ? "relation" : inc === "links" ? "link" : inc === "updates" ? "update" : null
        if (type) {
          const page = this.records(ctx, { type, item: item.id }) as { records: Params[]; cursor: string | null }
          view[inc] = { records: page.records, cursor: page.cursor }
          for (const rec of page.records) principals.add((rec.author ?? rec.created_by) as string)
        } else {
          const page = this.eventsList(ctx, { space: space.id, item: item.id }) as { events: ObjEvent[]; cursor: string | null }
          view.events = { events: page.events, cursor: page.cursor }
          for (const e of page.events) principals.add(e.actor)
        }
      }
    }
    view.principals = this.principalMap(principals)
    return view
  }

  // ---------------------------------------------------------------- listing

  private items(ctx: Ctx, p: Params): { items: ObjItemView[]; cursor: string | null; total: number | null; principals: ObjPrincipals } {
    let spaces: { space: Space; role: ObjRole }[]
    if (p.space !== undefined) spaces = [this.space(ctx, p.space)]
    else if (p.spaces !== undefined) {
      if (!Array.isArray(p.spaces) || p.spaces.length > 64) throw new RelayError("invalid_params", "spaces is a list of at most 64 spaces")
      spaces = p.spaces.map((s) => this.space(ctx, s))
    } else spaces = this.visibleSpaces(ctx.caller)
    const limit = p.limit === undefined ? Math.min(50, this.limits.objPageMax) : Number(p.limit)
    if (!Number.isInteger(limit) || limit < 1 || limit > this.limits.objPageMax)
      throw new RelayError("invalid_params", `limit is 1 to ${this.limits.objPageMax}`)
    if (!spaces.length) return { items: [], cursor: null, total: 0, principals: {} }
    for (const s of spaces) this.maintain(ctx, s.space)
    const filters: ObjFilter[] = []
    let q = typeof p.q === "string" ? p.q : ""
    if (p.q !== undefined && typeof p.q !== "string") throw new RelayError("invalid_params", "q is a string")
    let viewSort: ObjSort[] = []
    let decisions = false
    if (p.view !== undefined) {
      if (p.view === "my")
        filters.push({
          and: [
            {
              or: [
                { field: "owner", op: "eq", value: "me" },
                { field: "agent", op: "eq", value: ctx.caller.principal },
              ],
            },
            { field: "state_category", op: "nin", value: ["completed", "canceled"] },
          ],
        })
      else if (p.view === "my_agents") filters.push({ field: "agent", op: "in", value: ["$my_agents"] })
      else if (p.view === "decisions") decisions = true
      else if (typeof p.view === "string" && !p.view.startsWith("viw_") && !BUILTIN_VIEWS.has(p.view))
        throw new RelayError("invalid_params", "view is a view id, my, my_agents or decisions")
      else {
        const v = this.recordRow(ctx, "view", p.view)
        if (v.space !== null) {
          spaces = spaces.filter((s) => s.space.id === v.space)
          if (!spaces.length) return { items: [], cursor: null, total: 0, principals: {} }
        }
        const data = json<{ filter: unknown; sort: ObjSort[]; q?: string }>(v.data, { filter: null, sort: [] })
        if (data.filter) filters.push(checkFilter(data.filter, this.limits.objFilterNodes))
        if (data.q) q = [q, data.q].filter(Boolean).join(" ")
        viewSort = data.sort ?? []
      }
    }
    if (typeof p.filter === "string") {
      const parsed = parseObjQuery(p.filter)
      if (parsed.filter) filters.push(checkFilter(parsed.filter, this.limits.objFilterNodes))
      q = [q, parsed.q].filter(Boolean).join(" ")
    } else if (p.filter !== undefined && p.filter !== null) filters.push(checkFilter(p.filter, this.limits.objFilterNodes))
    const c = new Compiler(this, ctx, spaces, this.host.now())
    const where: string[] = [spaces.length === 1 ? `i.space = ?` : `i.space IN (SELECT value FROM json_each(?))`]
    const args: SqlValue[] = [spaces.length === 1 ? spaces[0]!.space.id : JSON.stringify(spaces.map((s) => s.space.id))]
    const mentionsArchived = filters.some((f) => namesField(f, "archived"))
    if (p.include_archived !== true && !mentionsArchived) where.push(`i.archived_at IS NULL`)
    for (const f of filters) {
      this.checkReviewFilter(f)
      where.push(c.filter(f))
    }
    args.push(...c.args)
    const sortKeys: { expr: string; dir: "asc" | "desc"; args: SqlValue[] }[] = []
    const peerReviews = decisions && p.reviews === true
    if (decisions) {
      const me = ctx.caller.principal
      const nh = c.needsHuman()
      const { sql: peer, args: peerArgs } = peerReviewGroup(peerReviews, me)
      const grp = `(CASE ${peer ? `WHEN ${peer} THEN 0` : ""} WHEN i.owner = ? AND ${nh.sql} THEN 1
        WHEN i.owner = ? AND EXISTS (SELECT 1 FROM obj_relations r JOIN obj_items s ON s.id = r.src WHERE r.dst = i.id AND r.type = 'blocks' AND r.removed_at IS NULL
          AND s.state_cat NOT IN ('completed', 'canceled') AND s.agent IS NULL AND s.archived_at IS NULL) THEN 2
        WHEN EXISTS (SELECT 1 FROM obj_notifs n WHERE n.principal = ? AND n.item = i.id AND n.reason IN ('mention', 'review') AND n.read_at IS NULL AND n.archived_at IS NULL) THEN 3
        WHEN i.owner = ? AND i.agent IS NULL AND i.state_cat = 'started' THEN 4 END)`
      const gargs = [...peerArgs, me, ...nh.args, me, me, me]
      where.push(
        `(${peer ? `${peer} OR ` : ""}i.owner = ? OR i.id IN (SELECT item FROM obj_notifs WHERE principal = ? AND reason IN ('mention', 'review') AND read_at IS NULL AND archived_at IS NULL))`,
        `${grp} IS NOT NULL AND i.state_cat NOT IN ('completed', 'canceled') AND i.archived_at IS NULL`,
      )
      args.push(...peerArgs, me, me, ...gargs)
      sortKeys.push({ expr: grp, dir: "asc", args: gargs }, { expr: "i.prio_rank", dir: "asc", args: [] }, { expr: "(i.due IS NULL)", dir: "asc", args: [] })
      sortKeys.push({ expr: "IFNULL(i.due, '')", dir: "asc", args: [] }, { expr: "i.updated_at", dir: "asc", args: [] })
    }
    const tokens = queryTokens(q)
    let exact: string | null = null
    const qt = q.trim()
    if (qt && SHORT_ID.test(qt.toUpperCase())) exact = this.byShortId(qt.toUpperCase())?.id ?? null
    else if (/^\d{1,9}$/.test(qt) && spaces.length === 1)
      exact = one<{ id: string }>(this.sql, `SELECT id FROM obj_items WHERE space = ? AND number = ?`, spaces[0]!.space.id, Number(qt))?.id ?? null
    if (tokens.length || exact) {
      const ranges = JSON.stringify(tokens.map((t) => [t, prefixEnd(t)]))
      const inRange = `t.term >= json_extract(r.value, '$[0]') AND t.term < json_extract(r.value, '$[1]')`
      const matchSql = tokens.length
        ? `i.id IN (SELECT t.item FROM json_each(?) r CROSS JOIN obj_terms t ON ${inRange} WHERE t.space IN (SELECT value FROM json_each(?)) GROUP BY t.item HAVING COUNT(DISTINCT r.key) = ?)`
        : "0"
      where.push(exact ? `(i.id = ? OR (${matchSql}))` : `(${matchSql})`)
      args.push(...(exact ? [exact] : []), ...(tokens.length ? [ranges, JSON.stringify(spaces.map((s) => s.space.id)), tokens.length] : []))
      if (!p.sort && !viewSort.length && !decisions) {
        const inTitle = `(SELECT COUNT(DISTINCT r.key) FROM json_each(?) r CROSS JOIN obj_terms t ON ${inRange} WHERE t.space = i.space AND t.item = i.id AND t.title = 1) = ?`
        const expr = `(${exact ? "(i.id = ?) * 2" : "0"} + ${tokens.length ? `(${inTitle})` : "0"})`
        sortKeys.push({ expr, dir: "desc", args: [...(exact ? [exact] : []), ...(tokens.length ? [ranges, tokens.length] : [])] })
      }
    }
    const sorts = checkSort(p.sort ?? (viewSort.length ? viewSort : undefined))
    if (!sortKeys.length || sorts.length)
      for (const s of sorts.length ? sorts : [{ field: "updated_at", dir: "desc" as const }])
        sortKeys.push(
          ...sortExprs(
            s,
            spaces.map((x) => x.space),
          ),
        )
    else if (!decisions) sortKeys.push({ expr: "i.updated_at", dir: "desc", args: [] })
    sortKeys.push({ expr: "i.id", dir: sortKeys.at(-1)?.dir ?? "asc", args: [] })
    const baseWhere = where.join(" AND ")
    let total: number | null = null
    if (p.count === true) {
      const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM (SELECT 1 FROM obj_items i WHERE ${baseWhere} LIMIT 10001)`, ...args)!.n
      total = n > 10000 ? null : n
    }
    const pageWhere = [baseWhere]
    const pageArgs = [...args]
    if (p.cursor !== undefined && p.cursor !== null) {
      const values = cursorValues(p.cursor, sortKeys.length + (peerReviews ? 1 : 0))
      if (peerReviews && values.pop() !== "peer_review") throw new RelayError("invalid_params", "invalid review cursor")
      const textKey = (expr: string) => expr === "i.id" || expr === "i.rank" || expr.startsWith("lower(") || expr.startsWith("IFNULL(i.")
      if (!values.every((v, k) => v === null || typeof v === (textKey(sortKeys[k]!.expr) ? "string" : "number")))
        throw new RelayError("invalid_params", "unknown or expired cursor: list again from the start")
      const ors: string[] = []
      for (let k = 0; k < sortKeys.length; k++) {
        const parts: string[] = []
        for (let j = 0; j < k; j++) {
          parts.push(`${sortKeys[j]!.expr} = ?`)
          pageArgs.push(...sortKeys[j]!.args, values[j]!)
        }
        parts.push(`${sortKeys[k]!.expr} ${sortKeys[k]!.dir === "asc" ? ">" : "<"} ?`)
        pageArgs.push(...sortKeys[k]!.args, values[k]!)
        ors.push(`(${parts.join(" AND ")})`)
      }
      pageWhere.push(`(${ors.join(" OR ")})`)
    }
    const select = sortKeys.map((k, i) => `${k.expr} AS k${i}`).join(", ")
    const orderArgs = sortKeys.flatMap((k) => k.args)
    const rows = this.sql.all<ItemRow & Record<string, SqlValue>>(
      `SELECT i.*, ${select} FROM obj_items i WHERE ${pageWhere.join(" AND ")} ORDER BY ${sortKeys.map((k) => `${k.expr} ${k.dir.toUpperCase()}`).join(", ")} LIMIT ?`,
      ...orderArgs,
      ...pageArgs,
      ...orderArgs,
      limit + 1,
    )
    const more = rows.length > limit
    const page = rows.slice(0, limit)
    const last = page.at(-1)
    const views = this.views(page, ctx.caller, { reviews: p.reviews === true, body: Array.isArray(p.fields) && p.fields.includes("body") })
    if (decisions) {
      const reasons = ["peer_review", "review", "blocked", "mention", "unassigned"] as const
      page.forEach((r, i) => {
        views[i]!.decision_reason = reasons[Number(r.k0)] ?? "review"
      })
    }
    const principals = new Set<string | null>()
    for (const v of views)
      principals
        .add(v.owner)
        .add(v.agent)
        .add(v.creator)
        .add(v.review?.latest?.reviewer ?? null)
        .add(v.review?.latest?.requested_by ?? null)
    return {
      items: views,
      cursor: more && last ? encodeCursor([...sortKeys.map((_, i) => last[`k${i}`]), ...(peerReviews ? ["peer_review"] : [])]) : null,
      total,
      principals: this.principalMap(principals),
    }
  }

  /** for the compiler: rows behind filter values */
  resolveFor(ctx: Ctx, field: string, v: unknown, spaces: Space[]): { ids: string[]; path?: string; size?: number } {
    if (field === "labels") {
      if (typeof v !== "string") throw new RelayError("invalid_params", "a label is an id or a name")
      const ids: string[] = []
      for (const s of spaces) {
        try {
          ids.push(this.labelId(s, v))
        } catch (error) {
          if (!(error instanceof RelayError) || error.code === "unavailable") throw error
        }
      }
      return { ids }
    }
    if (field === "cycle") {
      if (v === "current" || v === "next" || v === "previous") {
        const ids: string[] = []
        for (const s of spaces) {
          const today = todayIn(s.timezone, this.host.now())
          const cycles = this.sql
            .all<RecordRow>(`SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL`, s.id)
            .map((r) => ({ id: r.id, ...json<{ starts_on: string; ends_on: string }>(r.data, { starts_on: "", ends_on: "" }) }))
            .sort((a, b) => a.starts_on.localeCompare(b.starts_on))
          const hit =
            v === "current"
              ? cycles.find((c) => c.starts_on <= today && today <= c.ends_on)
              : v === "next"
                ? cycles.find((c) => c.starts_on > today)
                : cycles.filter((c) => c.ends_on < today).at(-1)
          if (hit) ids.push(hit.id)
        }
        return { ids }
      }
      return { ids: [String(v)] }
    }
    if (field === "space") return { ids: [this.space(ctx, v).space.id] }
    const { item } = this.item(ctx, v, field)
    return { ids: [item.id], path: item.path, size: item.r_issues }
  }

  myAgents(caller: ObjCaller): string[] | "all" {
    return this.host.myAgents(caller)
  }

  principalFor(ctx: Ctx, v: unknown): string {
    return this.principalInput(ctx, v, "filter")
  }

  // ---------------------------------------------------------------- records

  private recordRow(ctx: Ctx, type: ObjRecordType, ref: unknown): RecordRow {
    if (typeof ref !== "string") throw new RelayError("invalid_params", `a ${type} is an id`)
    const row = one<RecordRow>(this.sql, `SELECT * FROM obj_records WHERE id = ? AND type = ?`, ref, type)
    const spaceId = row?.space ?? (row?.item ? this.itemRow(row.item)?.space : undefined)
    const space = spaceId ? this.spaceById(spaceId) : undefined
    if (!row || (space && !this.roleOf(ctx.caller, space)) || (!space && type !== "view")) throw new RelayError("not_found", `no ${type} ${ref}`)
    if (type === "view") {
      const d = json<{ owner: string; shared: unknown }>(row.data, { owner: "", shared: false })
      if (d.owner !== ctx.caller.principal && !(d.shared === true && space)) throw new RelayError("not_found", `no view ${ref}`)
    }
    return row
  }

  private labelView(r: RecordRow): ObjLabel {
    const d = json<{ name: string; color: string; description?: string; parent: string | null }>(r.data, { name: "", color: "#000000", parent: null })
    return {
      id: r.id,
      space: this.spaceAddress(this.spaceById(r.space!)!),
      ...d,
      created_by: r.created_by,
      created_at: iso(r.created_at)!,
      updated_at: iso(r.updated_at)!,
      archived_at: iso(r.archived_at),
    }
  }

  private cycleRollup(space: string, cycle: string): ObjRollup {
    const agg = one<Record<string, number | null>>(
      this.sql,
      `SELECT COUNT(*) AS n, SUM(state_cat = 'completed') AS c, SUM(state_cat = 'started') AS s, SUM(state_cat = 'canceled') AS x,
        SUM(IFNULL(estimate, 1)) AS p, SUM(CASE WHEN state_cat = 'completed' THEN IFNULL(estimate, 1) ELSE 0 END) AS pc,
        SUM(CASE WHEN state_cat = 'started' THEN IFNULL(estimate, 1) ELSE 0 END) AS ps, SUM(CASE WHEN state_cat = 'canceled' THEN IFNULL(estimate, 1) ELSE 0 END) AS px
       FROM obj_items WHERE space = ? AND cycle = ? AND kind = 'issue' AND archived_at IS NULL`,
      space,
      cycle,
    )!
    return rollupOf([agg.n ?? 0, agg.c ?? 0, agg.s ?? 0, agg.x ?? 0, agg.p ?? 0, agg.pc ?? 0, agg.ps ?? 0, agg.px ?? 0])
  }

  /** points added to a running cycle after it started, for its `scope_added` */
  private noteCycleAdd(cycle: string, points: number, today: string): void {
    if (!(points > 0)) return
    const row = one<RecordRow>(this.sql, `SELECT * FROM obj_records WHERE id = ? AND type = 'cycle'`, cycle)
    if (!row) return
    const d = json<{ starts_on: string; ends_on: string; completed_at: number | null; added?: number }>(row.data, {
      starts_on: "",
      ends_on: "",
      completed_at: null,
    })
    if (d.completed_at !== null || today <= d.starts_on || today > d.ends_on) return
    this.sql.all(`UPDATE obj_records SET data = ? WHERE id = ?`, JSON.stringify({ ...d, added: (d.added ?? 0) + points }), cycle)
  }

  private cycleView(r: RecordRow, space: Space): ObjCycleView {
    const d = json<{ number: number; name: string | null; starts_on: string; ends_on: string; completed_at: number | null; final?: ObjRollup; added?: number }>(
      r.data,
      {
        number: 0,
        name: null,
        starts_on: "",
        ends_on: "",
        completed_at: null,
      },
    )
    const today = todayIn(space.timezone, this.host.now())
    const rollup = d.completed_at !== null && d.final ? d.final : this.cycleRollup(space.id, r.id)
    const rows = this.sql.all<{ date: string; points: number; completed: number; started: number }>(
      `SELECT * FROM obj_cycle_days WHERE cycle = ? ORDER BY date`,
      r.id,
    )
    const history: { date: string; points: number; points_completed: number; points_started: number }[] = []
    const last = today < d.ends_on ? today : d.ends_on
    if (rows.length) {
      const byDate = new Map(rows.map((h) => [h.date, h]))
      let start = d.starts_on < rows[0]!.date ? d.starts_on : rows[0]!.date
      const window = addDays(last, -(HISTORY_DAYS - 1))
      if (start < window) start = window
      let carry = [...rows].reverse().find((h) => h.date <= start) ?? rows[0]!
      for (let date = start; date <= last; date = addDays(date, 1)) {
        carry = byDate.get(date) ?? carry
        history.push({ date, points: carry.points, points_completed: carry.completed, points_started: carry.started })
      }
    }
    return {
      id: r.id,
      space: this.spaceAddress(space),
      number: d.number,
      name: d.name,
      starts_on: d.starts_on,
      ends_on: d.ends_on,
      status: today < d.starts_on ? "upcoming" : today > d.ends_on ? "past" : "current",
      rollup: { ...rollup, scope_added: d.added ?? 0, history },
      completed_at: iso(d.completed_at),
      created_by: r.created_by,
      created_at: iso(r.created_at)!,
      updated_at: iso(r.updated_at)!,
      archived_at: iso(r.archived_at),
    }
  }

  private recordView(r: RecordRow): Params {
    const space = r.space ? this.spaceById(r.space) : undefined
    switch (r.type) {
      case "label":
        return this.labelView(r) as unknown as Params
      case "cycle":
        return this.cycleView(r, space!) as unknown as Params
      default: {
        const d = json<Params>(r.data, {})
        return {
          id: r.id,
          type: r.type,
          ...(r.space ? { space: this.spaceAddress(space!) } : r.type === "view" ? { space: null } : {}),
          ...(r.item ? { [r.type === "milestone" ? "project" : "item"]: r.item } : {}),
          ...d,
          ...(r.type === "update" ? { author: r.created_by, created_at: iso(r.created_at), edited_at: iso((d.edited_at as number) ?? null) } : {}),
          ...(r.type === "milestone" ? { rollup: this.milestoneRollup(r.id, r.item!) } : {}),
          ...(r.type !== "update" ? { created_by: r.created_by, created_at: iso(r.created_at), updated_at: iso(r.updated_at) } : {}),
          archived_at: iso(r.archived_at),
        }
      }
    }
  }

  private milestoneRollup(id: string, project: string): ObjRollup {
    const p = this.itemRow(project)
    if (!p) return rollupOf(ZERO)
    const agg = one<Record<string, number | null>>(
      this.sql,
      `SELECT COUNT(*) AS n, SUM(state_cat = 'completed') AS c, SUM(state_cat = 'started') AS s, SUM(state_cat = 'canceled') AS x,
        SUM(IFNULL(estimate, 1)) AS p, SUM(CASE WHEN state_cat = 'completed' THEN IFNULL(estimate, 1) ELSE 0 END) AS pc,
        SUM(CASE WHEN state_cat = 'started' THEN IFNULL(estimate, 1) ELSE 0 END) AS ps, SUM(CASE WHEN state_cat = 'canceled' THEN IFNULL(estimate, 1) ELSE 0 END) AS px
       FROM obj_items WHERE space = ? AND milestone = ? AND kind = 'issue' AND archived_at IS NULL`,
      p.space,
      id,
    )!
    return rollupOf([agg.n ?? 0, agg.c ?? 0, agg.s ?? 0, agg.x ?? 0, agg.p ?? 0, agg.pc ?? 0, agg.ps ?? 0, agg.px ?? 0])
  }

  private commentView(r: {
    id: string
    item: string
    author: string
    body: string
    reply_to: string | null
    created_at: number
    edited_at: number | null
    deleted_at: number | null
    kind?: string
    error?: string | null
  }): Params {
    return {
      id: r.id,
      type: "comment",
      kind: r.kind ?? "comment",
      ...(r.error ? { error: r.error } : {}),
      item: r.item,
      author: r.author,
      body: r.deleted_at !== null ? "" : r.body,
      reply_to: r.reply_to,
      created_at: iso(r.created_at),
      edited_at: iso(r.edited_at),
      deleted_at: iso(r.deleted_at),
    }
  }

  private relationView(r: { id: string; type: string; src: string; dst: string; created_by: string; created_at: number }, side?: string): Params {
    return {
      id: r.id,
      relation: side !== undefined && r.type === "blocks" && r.dst === side ? "blocked_by" : r.type,
      from: r.src,
      to: r.dst,
      from_short_id: this.shortOf(r.src),
      to_short_id: this.shortOf(r.dst),
      created_by: r.created_by,
      created_at: iso(r.created_at),
    }
  }

  private linkView(r: {
    id: string
    item: string
    url: string
    kind: string
    title: string
    meta: string
    created_by: string
    created_at: number
    updated_at: number
  }): Params {
    return {
      id: r.id,
      item: r.item,
      url: r.url,
      kind: r.kind,
      title: r.title,
      meta: json(r.meta, {}),
      created_by: r.created_by,
      created_at: iso(r.created_at),
      updated_at: iso(r.updated_at),
    }
  }

  private records(ctx: Ctx, p: Params): unknown {
    const type = p.type as ObjRecordType
    if (!RECORD_TYPES.has(type)) throw new RelayError("invalid_params", `type is ${[...RECORD_TYPES].join(", ")}`)
    const removed = p.removed !== undefined
    if (removed && (p.removed !== true || (type !== "link" && type !== "relation")))
      throw new RelayError("invalid_params", "removed is true, with type link or relation")
    const gone = (r: { removed_at: number | null }): Params => (r.removed_at === null ? {} : { removed_at: iso(r.removed_at) })
    const limit = p.limit === undefined ? Math.min(50, this.limits.objPageMax) : Number(p.limit)
    if (!Number.isInteger(limit) || limit < 1 || limit > this.limits.objPageMax)
      throw new RelayError("invalid_params", `limit is 1 to ${this.limits.objPageMax}`)
    const after = p.cursor === undefined || p.cursor === null ? null : recordCursor(p.cursor)
    const principals = new Set<string>()
    const page = <T extends { id: string }>(rows: T[], key: (r: T) => number): { list: T[]; cursor: string | null } => {
      const more = rows.length > limit
      const list = rows.slice(0, limit)
      return { list, cursor: more ? encodeCursor([key(list.at(-1)!), list.at(-1)!.id]) : null }
    }
    const keyset = after ? `AND (created_at > ? OR (created_at = ? AND id > ?))` : ""
    const keyArgs: SqlValue[] = after ? [after[0], after[0], after[1]] : []
    if (type === "state") {
      const { space } = this.space(ctx, p.space)
      this.maintain(ctx, space)
      return {
        records: this.withExternal(
          [...space.st].sort((a, b) => a.position - b.position),
          "state",
          space.id,
        ),
        cursor: null,
        principals: {},
      }
    }
    if (type === "comment" || type === "relation" || type === "link") {
      const { item, space } = this.item(ctx, p.item)
      this.maintain(ctx, space)
      if (type === "comment") {
        const rows = this.sql.all<Parameters<Objectives["commentView"]>[0] & { id: string }>(
          `SELECT * FROM obj_comments WHERE item = ? ${keyset} ORDER BY created_at, id LIMIT ?`,
          item.id,
          ...keyArgs,
          limit + 1,
        )
        const { list, cursor } = page(rows, (r) => r.created_at)
        for (const r of list) principals.add(r.author)
        return {
          records: this.withExternal(
            list.map((r) => this.commentView(r) as Params & { id: string }),
            "comment",
          ),
          cursor,
          principals: this.principalMap(principals),
        }
      }
      if (type === "relation") {
        const seen = JSON.stringify(this.visibleSpaces(ctx.caller, true).map((v) => v.space.id))
        const rows = this.sql.all<Parameters<Objectives["relationView"]>[0] & { removed_at: number | null }>(
          `SELECT r.* FROM obj_relations r JOIN obj_items o ON o.id = CASE WHEN r.src = ? THEN r.dst ELSE r.src END
           WHERE (r.src = ? OR r.dst = ?)${removed ? "" : " AND r.removed_at IS NULL"} AND o.space IN (SELECT value FROM json_each(?))
           ${keyset.replaceAll("created_at", "r.created_at").replaceAll("id >", "r.id >")} ORDER BY r.created_at, r.id LIMIT ?`,
          item.id,
          item.id,
          item.id,
          seen,
          ...keyArgs,
          limit + 1,
        )
        const { list, cursor } = page(rows, (r) => r.created_at)
        for (const r of list) principals.add(r.created_by)
        return {
          records: this.withExternal(
            list.map((r) => ({ ...this.relationView(r, item.id), ...gone(r) }) as Params & { id: string }),
            "relation",
          ),
          cursor,
          principals: this.principalMap(principals),
          ...(removed ? { removed: true } : {}),
        }
      }
      const rows = this.sql.all<Parameters<Objectives["linkView"]>[0] & { removed_at: number | null }>(
        `SELECT * FROM obj_links WHERE item = ?${removed ? "" : " AND removed_at IS NULL"} ${keyset} ORDER BY created_at, id LIMIT ?`,
        item.id,
        ...keyArgs,
        limit + 1,
      )
      const { list, cursor } = page(rows, (r) => r.created_at)
      for (const r of list) principals.add(r.created_by)
      return {
        records: this.withExternal(
          list.map((r) => ({ ...this.linkView(r), ...gone(r) }) as Params & { id: string }),
          "link",
        ),
        cursor,
        principals: this.principalMap(principals),
        ...(removed ? { removed: true } : {}),
      }
    }
    let rows: RecordRow[]
    if (type === "milestone" || type === "update") {
      const { item, space } = this.item(ctx, p.item ?? p.project)
      this.maintain(ctx, space)
      rows = this.sql.all<RecordRow>(
        `SELECT * FROM obj_records WHERE item = ? AND type = ? ${keyset} ORDER BY created_at, id LIMIT ?`,
        item.id,
        type,
        ...keyArgs,
        limit + 1,
      )
    } else {
      const spaceId = type === "view" && (p.space === undefined || p.space === null) ? null : this.space(ctx, p.space).space.id
      if (spaceId) this.maintain(ctx, this.spaceById(spaceId)!)
      const pos = after
      const where = [spaceId ? `space = ?` : `space IS NULL`, `type = ?`]
      const args: SqlValue[] = [...(spaceId ? [spaceId] : []), type]
      if (type === "view") {
        where.push(
          spaceId
            ? `(json_type(data, '$.shared') = 'true' OR (json_type(data, '$.owner') = 'text' AND json_extract(data, '$.owner') = ?))`
            : `(json_type(data, '$.owner') = 'text' AND json_extract(data, '$.owner') = ?)`,
        )
        args.push(ctx.caller.principal)
      }
      if (pos) {
        where.push(`(position > ? OR (position = ? AND id > ?))`)
        args.push(pos[0], pos[0], pos[1])
      }
      rows = this.sql.all<RecordRow>(`SELECT * FROM obj_records WHERE ${where.join(" AND ")} ORDER BY position, id LIMIT ?`, ...args, limit + 1)
      const more = rows.length > limit
      const list = rows.slice(0, limit)
      for (const r of list) principals.add(r.created_by)
      const views = list.map((r) => this.recordView(r) as Params & { id: string })
      return {
        records: type === "view" ? views : this.withExternal(views, type),
        cursor: more ? encodeCursor([list.at(-1)!.position, list.at(-1)!.id]) : null,
        principals: this.principalMap(principals),
      }
    }
    const { list, cursor } = page(rows, (r) => r.created_at)
    for (const r of list) principals.add(r.created_by)
    return {
      records: this.withExternal(
        list.map((r) => this.recordView(r) as Params & { id: string }),
        type,
      ),
      cursor,
      principals: this.principalMap(principals),
    }
  }

  private put(ctx: Ctx, p: Params): unknown {
    const type = p.type as ObjRecordType
    if (!RECORD_TYPES.has(type)) throw new RelayError("invalid_params", `type is ${[...RECORD_TYPES].join(", ")}`)
    if (p.archived !== undefined && typeof p.archived !== "boolean") throw new RelayError("invalid_params", "archived is a boolean")
    if (p.external === undefined) {
      const out = this.putTyped(ctx, type, p) as Params
      return EXTERNAL_KINDS.has(type)
        ? this.withExternal([out as Params & { id: string }], type, type === "state" ? this.space(ctx, p.space).space.id : null)[0]
        : out
    }
    if (!EXTERNAL_KINDS.has(type)) throw new RelayError("invalid_params", `a ${type} carries no external`)
    const input = externalInput(p.external, false)
    const { external: _external, ...rest } = p
    const only = rest.id !== undefined && Object.keys(rest).every((k) => k === "type" || k === "id" || k === "space" || k === "client_id")
    const view = only ? this.externalTarget(ctx, type, rest) : (this.putTyped(ctx, type, rest) as Params & { id: string })
    const id = view.id
    const home = this.externalHome(ctx, type, id, rest)
    const plan = this.planExternal(home.space, type, id, input, 0)
    plan.apply()
    if (plan.changes) this.externalEvent(ctx, this.spaceById(home.space.id)!, home.item, plan.changes, { type, id })
    return this.withExternal([view], type, type === "state" ? home.space.id : null)[0]
  }

  /** a record changed only in its external entries: whoever may put it, and its view */
  private externalTarget(ctx: Ctx, type: ObjRecordType, p: Params): Params & { id: string } {
    const id = p.id
    if (typeof id !== "string") throw new RelayError("invalid_params", `id is a ${type} id`)
    switch (type) {
      case "state": {
        const { space, role } = this.space(ctx, p.space)
        this.mustAdmin(ctx, role, "change workflow states")
        const st = space.st.find((s) => s.id === id)
        if (!st) throw new RelayError("not_found", `no state ${id}`)
        return { ...st }
      }
      case "comment": {
        const c = one<Parameters<Objectives["commentView"]>[0]>(this.sql, `SELECT * FROM obj_comments WHERE id = ?`, id)
        if (!c) throw new RelayError("not_found", `no comment ${id}`)
        const { role } = this.hidden("comment", c.id, () => this.item(ctx, c.item))
        if (c.author !== ctx.caller.principal && role !== "admin") throw new RelayError("scope_refused", "only its author or a space admin edits a comment")
        return this.commentView(c) as Params & { id: string }
      }
      case "relation": {
        const r = one<Parameters<Objectives["relationView"]>[0]>(this.sql, `SELECT * FROM obj_relations WHERE id = ?`, id)
        if (!r) throw new RelayError("not_found", `no relation ${id}`)
        const a = this.hidden("relation", r.id, () => this.item(ctx, r.src))
        const b = this.hidden("relation", r.id, () => this.item(ctx, r.dst))
        if (!this.canEdit(ctx, a.role, a.space, a.item) && !this.canEdit(ctx, b.role, b.space, b.item))
          throw new RelayError("scope_refused", "relating items needs edit rights on one of them")
        return this.relationView(r) as Params & { id: string }
      }
      case "link": {
        const l = one<Parameters<Objectives["linkView"]>[0]>(this.sql, `SELECT * FROM obj_links WHERE id = ?`, id)
        if (!l) throw new RelayError("not_found", `no link ${id}`)
        const { item, space, role } = this.hidden("link", l.id, () => this.item(ctx, l.item))
        this.mustEdit(ctx, role, space, item)
        return this.linkView(l) as Params & { id: string }
      }
      default: {
        const row = this.recordRow(ctx, type, id)
        if (row.item !== null) {
          const { item, space, role } = this.item(ctx, row.item)
          this.mustEdit(ctx, role, space, item)
          if (type === "update" && row.created_by !== ctx.caller.principal && role !== "admin")
            throw new RelayError("scope_refused", "only its author or a space admin edits a status update")
        } else {
          const space = this.spaceById(row.space!)!
          const role = this.roleOf(ctx.caller, space)!
          if (type === "cycle") this.mustAdmin(ctx, role, "change cycles")
          if (role === "guest" || ctx.caller.kind === "agent")
            throw new RelayError("scope_refused", `only space members who are human, or admins, change ${type}s`)
        }
        return this.recordView(row) as Params & { id: string }
      }
    }
  }

  /** the space whose external ids a record's entries count in, and the item its events go on */
  private externalHome(ctx: Ctx, type: ObjRecordType, id: string, p: Params): { space: Space; item: ItemRow | null } {
    const at = (space: string, item: string | null) => ({ space: this.spaceById(space)!, item: item ? this.itemRow(item)! : null })
    switch (type) {
      case "state":
        return { space: this.space(ctx, p.space).space, item: null }
      case "comment":
      case "link": {
        const r = one<{ space: string; item: string }>(
          this.sql,
          `SELECT space, item FROM ${type === "comment" ? "obj_comments" : "obj_links"} WHERE id = ?`,
          id,
        )!
        return at(r.space, r.item)
      }
      case "relation": {
        const r = one<{ src: string }>(this.sql, `SELECT src FROM obj_relations WHERE id = ?`, id)!
        const src = this.itemRow(r.src)!
        return at(src.space, src.id)
      }
      default: {
        const r = one<{ space: string | null; item: string | null }>(this.sql, `SELECT space, item FROM obj_records WHERE id = ?`, id)!
        return r.item ? at(this.itemRow(r.item)!.space, r.item) : at(r.space!, null)
      }
    }
  }

  private putTyped(ctx: Ctx, type: ObjRecordType, p: Params): unknown {
    switch (type) {
      case "state":
        return this.putState(ctx, p)
      case "comment":
        return this.putComment(ctx, p)
      case "relation":
        return p.id === undefined ? this.putRelation(ctx, p) : this.putById(ctx, "relation", p)
      case "link":
        return p.id === undefined ? this.putLink(ctx, p) : this.putById(ctx, "link", p)
      default:
        return this.putRecord(ctx, type, p)
    }
  }

  /** a relation or link put by its id, as other records are: `archived: true` archives it as `obj_rm` does, otherwise it is put again */
  private putById(ctx: Ctx, type: "relation" | "link", p: Params): Params {
    if (typeof p.id !== "string") throw new RelayError("invalid_params", `id is a ${type} id`)
    if (p.archived !== undefined && typeof p.archived !== "boolean") throw new RelayError("invalid_params", "archived is a boolean")
    if (type === "relation") {
      const r = one<Parameters<Objectives["relationView"]>[0]>(this.sql, `SELECT * FROM obj_relations WHERE id = ?`, p.id)
      if (!r) throw new RelayError("not_found", `no relation ${p.id}`)
      this.hidden("relation", r.id, () => this.item(ctx, r.src))
      this.hidden("relation", r.id, () => this.item(ctx, r.dst))
      if (p.archived === true) {
        this.rm(ctx, { type, id: p.id })
        return this.relationView(one<Parameters<Objectives["relationView"]>[0]>(this.sql, `SELECT * FROM obj_relations WHERE id = ?`, p.id)!)
      }
      return this.putRelation(ctx, { item: r.src, relation: r.type, to: r.dst })
    }
    const l = one<Parameters<Objectives["linkView"]>[0]>(this.sql, `SELECT * FROM obj_links WHERE id = ?`, p.id)
    if (!l) throw new RelayError("not_found", `no link ${p.id}`)
    this.hidden("link", l.id, () => this.item(ctx, l.item))
    if (p.archived === true) {
      this.rm(ctx, { type, id: p.id })
      return this.linkView(one<Parameters<Objectives["linkView"]>[0]>(this.sql, `SELECT * FROM obj_links WHERE id = ?`, p.id)!)
    }
    if (p.url !== undefined && p.url !== l.url) throw new RelayError("invalid_params", "a link's url is its identity: put a new link instead")
    const { id: _id, archived: _archived, ...rest } = p
    return this.putLink(ctx, { kind: l.kind, title: l.title, meta: json(l.meta, {}), ...rest, item: l.item, url: l.url })
  }

  private putState(ctx: Ctx, p: Params): ObjState {
    const { space, role } = this.space(ctx, p.space)
    this.mustAdmin(ctx, role, "change workflow states")
    const states = [...space.st]
    const existing = p.id === undefined ? undefined : states.find((s) => s.id === p.id)
    if (p.id !== undefined && !existing) throw new RelayError("not_found", `no state ${String(p.id)}`)
    const next: ObjState = existing
      ? { ...existing }
      : {
          id: newId("st", this.host.now()),
          name: "",
          category: "unstarted",
          color: "#e2e2e2",
          position: states.reduce((m, s) => Math.max(m, s.position + 1), 0),
          needs_human: false,
        }
    if (p.name !== undefined || !existing) next.name = str(p.name, "name", 32)
    if (p.category !== undefined) {
      if (!CATEGORIES.includes(p.category as ObjCategory)) throw new RelayError("invalid_params", `category is ${CATEGORIES.join(", ")}`)
      if (existing && existing.category !== p.category && one(this.sql, `SELECT 1 FROM obj_items WHERE space = ? AND state = ? LIMIT 1`, space.id, existing.id))
        throw new RelayError("invalid_params", "a state in use keeps its category: add a new state and move its items")
      if (
        existing &&
        existing.category !== p.category &&
        existing.category !== "triage" &&
        !states.some((s) => s.id !== existing.id && s.category === existing.category)
      )
        throw new RelayError("invalid_params", `${existing.name} is the last ${existing.category} state`)
      next.category = p.category as ObjCategory
    }
    if (p.color !== undefined) {
      if (typeof p.color !== "string" || !COLOR.test(p.color)) throw new RelayError("invalid_params", "color is #rrggbb")
      next.color = p.color
    }
    if (p.position !== undefined) {
      if (typeof p.position !== "number" || !Number.isFinite(p.position)) throw new RelayError("invalid_params", "position is a number")
      next.position = p.position
    }
    if (p.needs_human !== undefined) {
      if (typeof p.needs_human !== "boolean") throw new RelayError("invalid_params", "needs_human is a boolean")
      next.needs_human = p.needs_human
    }
    if (p.description !== undefined) next.description = str(p.description, "description", 512, { empty: true })
    if (states.some((s) => s.id !== next.id && s.name.toLowerCase() === next.name.toLowerCase()))
      throw new RelayError("invalid_params", `a state ${next.name} exists`)
    if (states.length >= 64 && !existing) throw new RelayError("too_large", "a space has at most 64 states")
    this.scan(next.name, next.description ?? "")
    const list = existing ? states.map((s) => (s.id === next.id ? next : s)) : [...states, next]
    checkReviewDefaults(space.set, list)
    this.sql.all(`UPDATE obj_spaces SET states = ? WHERE id = ?`, JSON.stringify(list), space.id)
    this.event(
      ctx,
      this.spaceById(space.id)!,
      null,
      "space",
      { state: { from: existing ?? null, to: next } },
      { type: "state", id: next.id },
      `state ${next.name}`,
    )
    return next
  }

  private rmState(ctx: Ctx, p: Params): void {
    const { space, role } = this.space(ctx, p.space)
    this.mustAdmin(ctx, role, "change workflow states")
    const st = space.st.find((s) => s.id === p.id)
    if (!st) throw new RelayError("not_found", `no state ${String(p.id)}`)
    const used = one(this.sql, `SELECT 1 FROM obj_items WHERE space = ? AND state = ? LIMIT 1`, space.id, st.id)
    if (used) {
      if (p.move_to === undefined) throw new RelayError("invalid_params", `state ${st.name} is in use: pass move_to`)
      const to = this.stateOf(space, p.move_to)
      if (to.id === st.id) throw new RelayError("invalid_params", "move_to is another state")
      for (;;) {
        const rows = this.sql.all<ItemRow>(`SELECT * FROM obj_items WHERE space = ? AND state = ? ORDER BY id LIMIT ?`, space.id, st.id, RELEASE_PAGE)
        for (const row of rows) this.write(ctx, space, "admin", row, { state: to.id })
        if (rows.length < RELEASE_PAGE) break
      }
    }
    if (
      !space.st.some((s) => s.id !== st.id && s.category === st.category) &&
      ["triage", "backlog", "unstarted", "started", "completed", "canceled"].includes(st.category)
    ) {
      if (st.category !== "triage") throw new RelayError("invalid_params", `${st.name} is the last ${st.category} state`)
    }
    if (space.set.default_state === st.id || space.set.triage_state === st.id)
      throw new RelayError("invalid_params", `${st.name} is a default in the space settings`)
    const fresh = this.spaceById(space.id)!
    this.sql.all(`UPDATE obj_spaces SET states = ? WHERE id = ?`, JSON.stringify(fresh.st.filter((s) => s.id !== st.id)), space.id)
    this.sql.all(`DELETE FROM obj_external WHERE space = ? AND target = ? AND kind = 'state'`, space.id, st.id)
    this.event(ctx, this.spaceById(space.id)!, null, "space", { state: { from: st, to: null } }, { type: "state", id: st.id }, `removed state ${st.name}`)
  }

  private putComment(ctx: Ctx, p: Params): Params {
    const now = this.host.now()
    if (p.id !== undefined) {
      const c = one<Parameters<Objectives["commentView"]>[0] & { space: string }>(this.sql, `SELECT * FROM obj_comments WHERE id = ?`, String(p.id))
      if (!c) throw new RelayError("not_found", `no comment ${String(p.id)}`)
      const { item, space, role } = this.hidden("comment", c.id, () => this.item(ctx, c.item))
      if (c.author !== ctx.caller.principal && role !== "admin") throw new RelayError("scope_refused", "only its author or a space admin edits a comment")
      if (c.deleted_at !== null) throw new RelayError("invalid_params", "the comment is deleted")
      const body = text(p.body, "body")
      if (!body.trim()) throw new RelayError("invalid_params", "body is empty")
      this.scan(body)
      this.sql.all(`UPDATE obj_comments SET body = ?, edited_at = ? WHERE id = ?`, body, now, c.id)
      this.event(ctx, space, item, "comment_edited", null, { type: "comment", id: c.id }, "edited a comment")
      return this.commentView({ ...c, body, edited_at: now })
    }
    const { item, space, role } = this.item(ctx, p.item)
    if (ctx.caller.readOnly) throw new RelayError("unauthorized", "this session only reads objectives")
    void role
    const kind = p.kind ?? "comment"
    if (typeof kind !== "string" || !COMMENT_KINDS.has(kind)) throw new RelayError("invalid_params", "kind is comment, question, handback or decision")
    const body = text(p.body, "body")
    if (!body.trim()) throw new RelayError("invalid_params", "body is empty")
    this.scan(body)
    let reply: string | null = null
    if (p.reply_to !== undefined && p.reply_to !== null) {
      const parent = one<{ id: string; item: string; reply_to: string | null }>(
        this.sql,
        `SELECT id, item, reply_to FROM obj_comments WHERE id = ?`,
        String(p.reply_to),
      )
      if (!parent || parent.item !== item.id) throw new RelayError("not_found", `no comment ${String(p.reply_to)} on this item`)
      reply = parent.reply_to ?? parent.id
    }
    const { id } = this.insertComment(space, item, ctx.caller.principal, body, reply, kind, now)
    const mentioned = this.mentions(body, space)
    this.event(ctx, space, item, "commented", null, { type: "comment", id }, `commented: ${cut(body.replace(/\s+/g, " ").trim(), 140)}`, undefined, mentioned)
    const target = this.wakeTarget(item)
    if (target && ctx.caller.kind !== "agent") {
      const repliesToTarget = reply !== null && one(this.sql, `SELECT 1 FROM obj_comments WHERE id IN (?, ?) AND author = ?`, reply, String(p.reply_to), target)
      if (mentioned.includes(target) || repliesToTarget) this.implicitWake(ctx, this.spaceById(space.id)!, this.itemRow(item.id)!, "comment")
    }
    return this.commentView({
      id,
      item: item.id,
      author: ctx.caller.principal,
      body,
      reply_to: reply,
      created_at: now,
      edited_at: null,
      deleted_at: null,
      kind,
    })
  }

  private mentions(body: string, space: Space): string[] {
    const out = new Set<string>()
    for (const m of body.matchAll(/(?:^|[\s(])@((?:member:)?[A-Za-z0-9_][A-Za-z0-9._/-]{0,126})/g)) {
      const ref = m[1]!.replace(/[.,;:!?)]+$/, "")
      const id = this.host.resolve(ref)
      if (id && this.principalRole(id, space)) out.add(id)
      if (out.size >= 32) break
    }
    return [...out]
  }

  private putRelation(ctx: Ctx, p: Params): Params {
    const asked = p.relation
    if (typeof asked !== "string" || !(RELATION_TYPES.has(asked) || asked === "blocked_by"))
      throw new RelayError("invalid_params", "relation is blocks, blocked_by, related or duplicate")
    const type = asked === "blocked_by" ? "blocks" : asked
    const first = this.item(ctx, p.from ?? p.item, "item")
    const second = this.item(ctx, p.to, "to")
    const [a, b] = asked === "blocked_by" ? [second, first] : [first, second]
    if (a.item.id === b.item.id) throw new RelayError("invalid_params", "an item relates to another item")
    if (!this.canEdit(ctx, a.role, a.space, a.item) && !this.canEdit(ctx, b.role, b.space, b.item))
      throw new RelayError("scope_refused", "relating items needs edit rights on one of them")
    const [src, dst] = type === "related" && a.item.id > b.item.id ? [b.item.id, a.item.id] : [a.item.id, b.item.id]
    const dup = one<Parameters<Objectives["relationView"]>[0] & { removed_at: number | null }>(
      this.sql,
      `SELECT * FROM obj_relations WHERE type = ? AND src = ? AND dst = ?`,
      type,
      src,
      dst,
    )
    if (dup && dup.removed_at === null) return this.relationView(dup)
    for (const end of [a.item.id, b.item.id]) {
      const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM obj_relations WHERE (src = ? OR dst = ?) AND removed_at IS NULL`, end, end)!.n
      if (n >= this.limits.objRelationsMax)
        throw new RelayError("too_large", `objRelationsMax: ${this.limits.objRelationsMax} relations, and this would be ${n + 1}`)
    }
    const now = this.host.now()
    const id = dup?.id ?? newId("rel", now)
    if (dup) this.sql.all(`UPDATE obj_relations SET removed_at = NULL, created_by = ?, created_at = ? WHERE id = ?`, ctx.caller.principal, now, id)
    else
      this.sql.all(
        `INSERT INTO obj_relations (id, space, type, src, dst, created_by, created_at, removed_at) VALUES (?, ?, ?, ?, ?, ?, ?, NULL)`,
        id,
        a.space.id,
        type,
        src,
        dst,
        ctx.caller.principal,
        now,
      )
    const summary = `${type === "blocks" ? "blocks" : type === "duplicate" ? "duplicates" : "relates to"} ${this.shortId(b.space, b.item)}`
    this.event(ctx, a.space, a.item, "related", { relation: { from: null, to: { type, to: b.item.id } } }, { type: "relation", id }, summary)
    this.event(
      ctx,
      this.spaceById(b.space.id)!,
      b.item,
      "related",
      { relation: { from: null, to: { type, from: a.item.id } } },
      { type: "relation", id },
      `${type === "blocks" ? "blocked by" : type === "duplicate" ? "duplicated by" : "related to"} ${this.shortId(a.space, a.item)}`,
    )
    if (type === "duplicate" && a.item.kind === "issue" && !DONE.has(a.item.state_cat)) {
      const canceled = [...a.space.st].sort((x, y) => x.position - y.position).find((s) => s.category === "canceled")
      if (canceled) this.write(ctx, this.spaceById(a.space.id)!, "admin", this.itemRow(a.item.id)!, { state: canceled.id })
    }
    return this.relationView({ id, type, src, dst, created_by: ctx.caller.principal, created_at: now })
  }

  private putLink(ctx: Ctx, p: Params): Params {
    const out = this.putLinkRecord(ctx, p)
    if (ctx.signal) {
      const row = this.itemRow(ctx.signal.item)!
      ctx.signal = undefined
      this.implicitWake(ctx, this.spaceById(row.space)!, row, "pr")
    }
    return out
  }

  private putLinkRecord(ctx: Ctx, p: Params): Params {
    const { item, space, role } = this.item(ctx, p.item)
    this.mustEdit(ctx, role, space, item)
    const url = str(p.url, "url", 2048)
    if (!/^(https?:\/\/|scp:)/i.test(url)) throw new RelayError("invalid_params", "url is http(s) or scp:")
    const kind = p.kind ?? "other"
    if (typeof kind !== "string" || !LINK_KINDS.has(kind)) throw new RelayError("invalid_params", `kind is ${[...LINK_KINDS].join(", ")}`)
    const signal = p.signal
    if (signal !== undefined && signal !== "review" && signal !== "comment" && signal !== "check_failed")
      throw new RelayError("invalid_params", "signal is review, comment or check_failed")
    if (signal !== undefined && kind !== "pr") throw new RelayError("invalid_params", "a signal is for a pr link")
    if (signal !== undefined) ctx.signal = { item: item.id }
    const title = p.title === undefined ? cut(url, 256) : str(p.title, "title", 256)
    const meta = p.meta === undefined ? {} : p.meta
    if (!isObj(meta) || bytes(JSON.stringify(meta)) > 2048) throw new RelayError("invalid_params", "meta is an object of at most 2048 bytes")
    this.scan(url, title, JSON.stringify(meta))
    const now = this.host.now()
    const existing = one<{ id: string; created_by: string; created_at: number; removed_at: number | null; kind: string; meta: string }>(
      this.sql,
      `SELECT id, created_by, created_at, removed_at, kind, meta FROM obj_links WHERE item = ? AND url = ?`,
      item.id,
      url,
    )
    const active = () => one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM obj_links WHERE item = ? AND removed_at IS NULL`, item.id)!.n
    if (existing && existing.removed_at !== null && active() >= this.limits.objLinksMax)
      throw new RelayError("too_large", `objLinksMax: ${this.limits.objLinksMax} links, and this would be ${active() + 1}`)
    protectCompleted(
      space.set.review,
      item,
      linkChangesMaterial(existing?.removed_at === null ? { kind: existing.kind, meta: json(existing.meta, {}) } : null, { kind, meta }),
    )
    if (existing) {
      this.sql.all(
        `UPDATE obj_links SET kind = ?, title = ?, meta = ?, updated_at = ?, removed_at = NULL WHERE id = ?`,
        kind,
        title,
        JSON.stringify(meta),
        now,
        existing.id,
      )
      this.reconcileItem(ctx, space, item)
      this.event(ctx, space, item, "linked", { link: { from: null, to: { url, kind, meta } } }, { type: "link", id: existing.id }, `updated link ${title}`)
      return this.linkView({
        id: existing.id,
        item: item.id,
        url,
        kind,
        title,
        meta: JSON.stringify(meta),
        created_by: existing.created_by,
        created_at: existing.created_at,
        updated_at: now,
      })
    }
    const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM obj_links WHERE item = ? AND removed_at IS NULL`, item.id)!.n
    if (n >= this.limits.objLinksMax) throw new RelayError("too_large", `objLinksMax: ${this.limits.objLinksMax} links, and this would be ${n + 1}`)
    const id = newId("lnk", now)
    this.sql.all(
      `INSERT INTO obj_links (id, space, item, url, kind, title, meta, created_by, created_at, updated_at, removed_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL)`,
      id,
      space.id,
      item.id,
      url,
      kind,
      title,
      JSON.stringify(meta),
      ctx.caller.principal,
      now,
      now,
    )
    this.reconcileItem(ctx, space, item)
    this.event(ctx, space, item, "linked", { link: { from: null, to: { url, kind } } }, { type: "link", id }, `linked ${kind} ${title}`)
    return this.linkView({
      id,
      item: item.id,
      url,
      kind,
      title,
      meta: JSON.stringify(meta),
      created_by: ctx.caller.principal,
      created_at: now,
      updated_at: now,
    })
  }

  private putRecord(ctx: Ctx, type: ObjRecordType, p: Params): Params {
    const now = this.host.now()
    let existing = p.id === undefined ? undefined : this.recordRow(ctx, type, p.id)
    if (p.archived !== undefined && typeof p.archived !== "boolean") throw new RelayError("invalid_params", "archived is a boolean")
    let space: Space | null = null
    let item: ItemRow | null = null
    let role: ObjRole = "guest"
    if (type === "milestone" || type === "update") {
      const found = existing ? this.item(ctx, existing.item) : this.item(ctx, p.item ?? p.project)
      item = found.item
      space = found.space
      role = found.role
      if (type === "milestone" && item.kind !== "project") throw new RelayError("invalid_params", "a milestone belongs to a project")
      if (type === "update" && item.kind === "issue") throw new RelayError("invalid_params", "a status update is posted on a project or an initiative")
      this.mustEdit(ctx, role, space, item)
      if (type === "update" && existing && existing.created_by !== ctx.caller.principal && role !== "admin")
        throw new RelayError("scope_refused", "only its author or a space admin edits a status update")
    } else if (type === "view" && (existing ? existing.space === null : p.space === undefined || p.space === null)) {
      if (existing && json<{ owner: string }>(existing.data, { owner: "" }).owner !== ctx.caller.principal)
        throw new RelayError("scope_refused", "only its owner changes a view")
    } else {
      const found = existing
        ? { space: this.spaceById(existing.space!)!, role: this.roleOf(ctx.caller, this.spaceById(existing.space!)!)! }
        : this.space(ctx, p.space)
      space = found.space
      role = found.role
      ctx.touched?.add(space.id)
      if (type === "cycle") this.mustAdmin(ctx, role, "change cycles")
      if ((type === "label" || type === "template") && (role === "guest" || ctx.caller.kind === "agent"))
        throw new RelayError("scope_refused", `only space members who are human, or admins, change ${type}s`)
      if (type === "view" && existing) {
        const d = json<{ owner: string }>(existing.data, { owner: "" })
        if (d.owner !== ctx.caller.principal && role !== "admin") throw new RelayError("scope_refused", "only its owner or a space admin changes a view")
        if (json<{ shared?: boolean }>(existing.data, {}).shared === true && (role === "guest" || ctx.caller.kind === "agent"))
          throw new RelayError("scope_refused", "a shared view needs a human space member")
      }
      if (existing) {
        this.maintain(ctx, space)
        existing = this.recordRow(ctx, type, p.id)
      }
    }
    const old = existing ? json<Params>(existing.data, {}) : {}
    const data: Params = { ...old }
    const pick = (k: string) => p[k] !== undefined || !existing
    switch (type) {
      case "label": {
        if (pick("name")) data.name = str(p.name, "name", 48)
        if (pick("color")) {
          const color = p.color ?? "#bec2c8"
          if (typeof color !== "string" || !COLOR.test(color)) throw new RelayError("invalid_params", "color is #rrggbb")
          data.color = color
        }
        if (p.description !== undefined) data.description = str(p.description, "description", 512, { empty: true })
        if (pick("parent")) {
          const parent = p.parent ?? null
          if (parent !== null) {
            const pr = this.recordRow(ctx, "label", parent)
            const nested =
              existing &&
              (pr.id === existing.id ||
                this.sql
                  .all<RecordRow>(`SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL`, space!.id)
                  .some((r) => json<{ parent: string | null }>(r.data, { parent: null }).parent === existing.id))
            if (pr.space !== space!.id || json<{ parent: string | null }>(pr.data, { parent: null }).parent || nested)
              throw new RelayError("invalid_params", "a label group is a top-level label of the space")
          }
          data.parent = parent
        }
        const siblings = this.sql.all<RecordRow>(`SELECT * FROM obj_records WHERE space = ? AND type = 'label' AND archived_at IS NULL`, space!.id)
        const active = p.archived === undefined ? !existing || existing.archived_at === null : p.archived !== true
        const joining = active && (!existing || existing.archived_at !== null)
        if (active && (joining || pick("parent")) && typeof data.parent === "string") {
          const group = siblings.find((x) => x.id === data.parent)
          if (!group || json<{ parent: string | null }>(group.data, { parent: null }).parent)
            throw new RelayError("invalid_params", "a label group is a top-level label of the space")
        }
        if (joining && siblings.length >= this.limits.objLabelsMax)
          throw new RelayError("too_large", `objLabelsMax: ${this.limits.objLabelsMax} labels, and this would be ${siblings.length + 1}`)
        if (
          active &&
          siblings.some((s) => {
            const d = json<{ name: string; parent: string | null }>(s.data, { name: "", parent: null })
            return s.id !== existing?.id && d.name.toLowerCase() === String(data.name).toLowerCase() && d.parent === data.parent
          })
        )
          throw new RelayError("invalid_params", `a label ${String(data.name)} exists`)
        this.scan(String(data.name), String(data.description ?? ""))
        break
      }
      case "cycle": {
        if (pick("starts_on")) data.starts_on = this.dateField(p.starts_on, "starts_on")
        if (pick("ends_on")) data.ends_on = this.dateField(p.ends_on, "ends_on")
        if (p.name !== undefined) data.name = p.name === null ? null : str(p.name, "name", 64)
        if (!existing) data.name = data.name ?? null
        if (data.name !== null) this.scan(String(data.name))
        if (String(data.ends_on) < String(data.starts_on)) throw new RelayError("invalid_params", "a cycle ends on or after it starts")
        const others = this.sql.all<RecordRow>(`SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL`, space!.id)
        for (const o of others) {
          if (o.id === existing?.id) continue
          const d = json<{ starts_on: string; ends_on: string }>(o.data, { starts_on: "", ends_on: "" })
          if (!(String(data.ends_on) < d.starts_on || String(data.starts_on) > d.ends_on))
            throw new RelayError("invalid_params", "cycles of a space never overlap")
        }
        if (!existing) {
          data.number = others.reduce((m, o) => Math.max(m, json<{ number: number }>(o.data, { number: 0 }).number), 0) + 1
          data.completed_at = null
        }
        break
      }
      case "milestone":
        if (pick("name")) data.name = str(p.name, "name", 64)
        if (pick("target_on")) data.target_on = p.target_on === undefined || p.target_on === null ? null : this.dateField(p.target_on, "target_on")
        if (pick("description")) data.description = p.description === undefined ? "" : str(p.description, "description", 4096, { empty: true })
        this.scan(String(data.name), String(data.description ?? ""))
        break
      case "update": {
        if (pick("health")) {
          if (p.health !== "on_track" && p.health !== "at_risk" && p.health !== "off_track")
            throw new RelayError("invalid_params", "health is on_track, at_risk or off_track")
          data.health = p.health
        }
        if (pick("body")) data.body = p.body === undefined ? "" : text(p.body, "body")
        if (existing) data.edited_at = now
        this.scan(String(data.body))
        break
      }
      case "view": {
        if (pick("name")) data.name = str(p.name, "name", 64)
        if (!existing) data.owner = ctx.caller.principal
        if (pick("shared")) {
          const shared = p.shared ?? false
          if (typeof shared !== "boolean") throw new RelayError("invalid_params", "shared is a boolean")
          if (shared && (!space || role === "guest" || ctx.caller.kind === "agent"))
            throw new RelayError("scope_refused", "a shared view needs a human space member")
          data.shared = shared
        }
        if (pick("layout")) {
          const layout = p.layout ?? "list"
          if (layout !== "list" && layout !== "board" && layout !== "timeline") throw new RelayError("invalid_params", "layout is list, board or timeline")
          data.layout = layout
        }
        if (pick("filter")) {
          const f = p.filter ?? null
          const parsed = typeof f === "string" ? parseObjQuery(f) : null
          data.filter =
            f === null
              ? null
              : parsed
                ? parsed.filter
                  ? checkFilter(parsed.filter, this.limits.objFilterNodes)
                  : null
                : checkFilter(f, this.limits.objFilterNodes)
          if (data.filter) this.checkReviewFilter(data.filter as ObjFilter)
          data.q = parsed?.q ? parsed.q : null
        }
        if (pick("sort")) data.sort = checkSort(p.sort ?? [])
        for (const g of ["group", "sub_group"] as const) {
          if (pick(g)) {
            const v = p[g] ?? (g === "group" ? "state" : null)
            if (v !== null && (typeof v !== "string" || !GROUPS.has(v))) throw new RelayError("invalid_params", `${g} is ${[...GROUPS].join(", ")}`)
            data[g] = v
          }
        }
        if (pick("show_sub_issues")) data.show_sub_issues = p.show_sub_issues ?? true
        if (pick("show_completed")) {
          const v = p.show_completed ?? "week"
          if (v !== "all" && v !== "week" && v !== "none") throw new RelayError("invalid_params", "show_completed is all, week or none")
          data.show_completed = v
        }
        if (pick("columns")) {
          const v = p.columns ?? null
          if (v !== null && (!Array.isArray(v) || v.length > 32 || v.some((x) => typeof x !== "string")))
            throw new RelayError("invalid_params", "columns is a list of field names")
          data.columns = v
        }
        if (!existing && space) {
          const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM obj_records WHERE space = ? AND type = 'view'`, space.id)!.n
          if (n >= this.limits.objViewsMax) throw new RelayError("too_large", `objViewsMax: ${this.limits.objViewsMax} views, and this would be ${n + 1}`)
        }
        this.scan(String(data.name))
        break
      }
      case "template": {
        if (pick("name")) data.name = str(p.name, "name", 64)
        if (pick("kind")) {
          if (p.kind !== "issue" && p.kind !== "project") throw new RelayError("invalid_params", "a template is of kind issue or project")
          data.kind = p.kind
        }
        if (pick("fields")) {
          const f = p.fields ?? {}
          if (!isObj(f) || "space" in f || "kind" in f || "parent" in f)
            throw new RelayError("invalid_params", "fields is an item create without space, kind and parent")
          if ("external" in f || "ext_key" in f) throw new RelayError("invalid_params", "a template carries no external entries: they name one item")
          data.fields = f
        }
        if (pick("children")) {
          const c = p.children ?? []
          if (!Array.isArray(c) || c.length > 50 || c.some((x) => !isObj(x) || "space" in x || "parent" in x))
            throw new RelayError("invalid_params", "children is a list of at most 50 item creates")
          if (c.some((x) => "external" in (x as Params) || "ext_key" in (x as Params)))
            throw new RelayError("invalid_params", "a template carries no external entries: they name one item")
          data.children = c
        }
        if (JSON.stringify(data).length > 262_144) throw new RelayError("too_large", "a template is at most 256 KiB")
        this.scan(JSON.stringify(data))
        break
      }
    }
    if (p.position !== undefined) {
      if (typeof p.position !== "number" || !Number.isFinite(p.position)) throw new RelayError("invalid_params", "position is a number")
    }
    const position = typeof p.position === "number" ? p.position : (existing?.position ?? (type === "cycle" ? Number(data.number) : now))
    const archived = p.archived === undefined ? (existing?.archived_at ?? null) : p.archived === true ? (existing?.archived_at ?? now) : null
    if (existing) {
      this.sql.all(
        `UPDATE obj_records SET data = ?, position = ?, updated_at = ?, archived_at = ? WHERE id = ?`,
        JSON.stringify(data),
        position,
        now,
        archived,
        existing.id,
      )
    } else {
      const id = newId({ label: "lbl", cycle: "cyc", milestone: "ms", view: "viw", template: "tpl", update: "upd" }[type as "label"] ?? "rec", now)
      this.sql.all(
        `INSERT INTO obj_records (id, space, item, type, position, data, created_by, created_at, updated_at, archived_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        id,
        space?.id ?? null,
        item?.id ?? null,
        type,
        position,
        JSON.stringify(data),
        ctx.caller.principal,
        now,
        now,
        archived,
      )
      p = { ...p, id }
      if (type === "cycle" && space) {
        const today = todayIn(space.timezone, now)
        if (String(data.starts_on) <= today && today <= String(data.ends_on)) this.recordDay(id, space, today)
      }
    }
    const row = one<RecordRow>(this.sql, `SELECT * FROM obj_records WHERE id = ?`, String(p.id ?? existing!.id))!
    if (type === "update" && item && space) {
      const latest = one<RecordRow>(
        this.sql,
        `SELECT * FROM obj_records WHERE item = ? AND type = 'update' ORDER BY created_at DESC, id DESC LIMIT 1`,
        item.id,
      )!
      const health = json<{ health: ObjHealth }>(latest.data, { health: "on_track" }).health
      if (health !== item.health || latest.created_at !== item.health_at)
        this.sql.all(
          `UPDATE obj_items SET health = ?, health_at = ?, version = version + 1, updated_at = ? WHERE id = ?`,
          health,
          latest.created_at,
          now,
          item.id,
        )
      const fresh = this.itemRow(item.id)!
      const changes = health !== item.health ? { health: { from: item.health, to: health } } : null
      if (!existing) this.event(ctx, space, fresh, "posted", changes, { type: "update", id: row.id }, `posted an update: ${health.replace("_", " ")}`)
      else this.event(ctx, space, fresh, "updated", changes, { type: "update", id: row.id }, "edited a status update")
    } else if (space && type !== "view") {
      const target = item ? (this.itemRow(item.id) ?? null) : null
      this.event(
        ctx,
        this.spaceById(space.id)!,
        target,
        target ? "updated" : "space",
        null,
        { type, id: row.id },
        `${existing ? "changed" : "added"} ${type} ${String(data.name ?? "")}`.trim(),
      )
    } else if (space && type === "view" && (data.shared === true || old.shared === true)) {
      const verb = row.archived_at !== null ? "archived" : !existing ? "shared" : data.shared === true ? "changed" : "stopped sharing"
      const name = data.shared === true && row.archived_at === null ? data.name : old.shared === true ? (old.name ?? data.name) : data.name
      this.event(ctx, this.spaceById(space.id)!, null, "space", null, { type, id: row.id }, `${verb} view ${String(name ?? "")}`.trim())
    }
    return this.recordView(row)
  }

  /** a record whose item the caller cannot see answers as a missing record, with the same text */
  private hidden<T>(type: string, id: string, fn: () => T): T {
    try {
      return fn()
    } catch (error) {
      if (error instanceof RelayError && error.code === "not_found") throw new RelayError("not_found", `no ${type} ${id}`)
      throw error
    }
  }

  private dateField(v: unknown, k: string): string {
    if (typeof v !== "string" || !DATE.test(v) || Number.isNaN(Date.parse(`${v}T00:00:00Z`))) throw new RelayError("invalid_params", `${k} is YYYY-MM-DD`)
    return v
  }

  private rm(ctx: Ctx, p: Params): { removed: true } {
    const type = p.type as ObjRecordType
    if (!RECORD_TYPES.has(type)) throw new RelayError("invalid_params", `type is ${[...RECORD_TYPES].join(", ")}`)
    const now = this.host.now()
    if (type === "state") {
      this.rmState(ctx, p)
      return { removed: true }
    }
    if (type === "comment") {
      const c = one<{ id: string; item: string; author: string; deleted_at: number | null }>(this.sql, `SELECT * FROM obj_comments WHERE id = ?`, String(p.id))
      if (!c) throw new RelayError("not_found", `no comment ${String(p.id)}`)
      const { item, space, role } = this.hidden("comment", c.id, () => this.item(ctx, c.item))
      if (c.author !== ctx.caller.principal && role !== "admin") throw new RelayError("scope_refused", "only its author or a space admin deletes a comment")
      if (c.deleted_at === null) {
        this.sql.all(`UPDATE obj_comments SET deleted_at = ? WHERE id = ?`, now, c.id)
        this.event(ctx, space, item, "comment_deleted", null, { type: "comment", id: c.id }, "deleted a comment")
      }
      return { removed: true }
    }
    if (type === "relation") {
      const r = one<{ id: string; type: string; src: string; dst: string; removed_at: number | null }>(
        this.sql,
        `SELECT * FROM obj_relations WHERE id = ?`,
        String(p.id),
      )
      if (!r) throw new RelayError("not_found", `no relation ${String(p.id)}`)
      const a = this.hidden("relation", r.id, () => this.item(ctx, r.src))
      const b = this.hidden("relation", r.id, () => this.item(ctx, r.dst))
      if (r.removed_at !== null) return { removed: true }
      if (!this.canEdit(ctx, a.role, a.space, a.item) && !this.canEdit(ctx, b.role, b.space, b.item))
        throw new RelayError("scope_refused", "removing a relation needs edit rights on one end")
      this.sql.all(`UPDATE obj_relations SET removed_at = ? WHERE id = ?`, now, r.id)
      this.event(
        ctx,
        a.space,
        a.item,
        "unrelated",
        { relation: { from: { type: r.type, to: r.dst }, to: null } },
        { type: "relation", id: r.id },
        `no longer ${r.type} ${this.shortId(b.space, b.item)}`,
      )
      this.event(
        ctx,
        this.spaceById(b.space.id)!,
        b.item,
        "unrelated",
        { relation: { from: { type: r.type, from: r.src }, to: null } },
        { type: "relation", id: r.id },
        `no longer ${r.type === "blocks" ? "blocked by" : r.type === "duplicate" ? "duplicated by" : "related to"} ${this.shortId(a.space, a.item)}`,
      )
      return { removed: true }
    }
    if (type === "link") {
      const l = one<{ id: string; item: string; url: string; removed_at: number | null }>(this.sql, `SELECT * FROM obj_links WHERE id = ?`, String(p.id))
      if (!l) throw new RelayError("not_found", `no link ${String(p.id)}`)
      const { item, space, role } = this.hidden("link", l.id, () => this.item(ctx, l.item))
      if (l.removed_at !== null) return { removed: true }
      this.mustEdit(ctx, role, space, item)
      protectCompleted(space.set.review, item, true)
      this.sql.all(`UPDATE obj_links SET removed_at = ? WHERE id = ?`, now, l.id)
      this.reconcileItem(ctx, space, item)
      this.event(ctx, space, item, "unlinked", { link: { from: { url: l.url }, to: null } }, { type: "link", id: l.id }, `unlinked ${l.url}`)
      return { removed: true }
    }
    if (p.id === undefined || p.id === null) throw new RelayError("invalid_params", "id names the record to remove")
    this.putRecord(ctx, type, { id: p.id, archived: true })
    return { removed: true }
  }

  // ---------------------------------------------------------------- subscriptions, events, notifications

  private subscribe(ctx: Ctx, p: Params): { subscribed: boolean; events?: ObjEvent[] } {
    if (typeof p.topic === "string") {
      const home = p.topic.slice(0, Math.max(0, p.topic.lastIndexOf("#"))).replace(/\/$/, "")
      if (home && !this.host.isHome(home)) throw new RelayError("not_found", `no topic ${p.topic}`)
      const name = p.topic.slice(p.topic.lastIndexOf("#") + 1)
      const target = this.topicTarget(ctx.caller, name)
      if (!target) throw new RelayError("invalid_params", "topic is <home>/#obj.<space>[.<n>]")
      const { topic: _, replay, item: _item, space: _space, ...rest } = p
      const out: { subscribed: boolean; events?: ObjEvent[] } = this.subscribe(ctx, { ...rest, ...target })
      const n = replay === true ? 20 : typeof replay === "number" ? Math.min(100, Math.max(0, Math.floor(replay))) : 0
      if (n && out.subscribed) out.events = this.recentEvents(ctx.caller, target, n)
      return out
    }
    const on = p.on ?? true
    if (typeof on !== "boolean") throw new RelayError("invalid_params", "on is a boolean")
    let target: string
    let space: Space
    let role: ObjRole
    if (p.item !== undefined) {
      const f = this.item(ctx, p.item)
      target = f.item.id
      space = f.space
      role = f.role
    } else {
      const f = this.space(ctx, p.space)
      target = f.space.id
      space = f.space
      role = f.role
    }
    let principal = ctx.caller.principal
    if (p.principal !== undefined) {
      principal = this.principalInput(ctx, p.principal, "principal")
      if (principal !== ctx.caller.principal && role !== "admin" && !(ctx.caller.kind === "agent" && this.host.authority(ctx.caller.principal, principal)))
        throw new RelayError("scope_refused", "subscribing another principal needs a space admin or authority over that agent")
      if (!this.principalRole(principal, space)) throw new RelayError("invalid_params", "that principal is not a member of the space")
    }
    if (on) this.sub(target, principal, space.id)
    else this.sql.all(`DELETE FROM obj_subs WHERE target = ? AND principal = ?`, target, principal)
    return { subscribed: on }
  }

  /** the item or space a `#obj.<space>[.<n>]` topic name names, for SPEC 20 subscribe, or null */
  topicTarget(caller: ObjCaller, name: string): { item?: string; space?: string } | null {
    const m = /^obj\.([a-z0-9][a-z0-9-]{0,31})(?:\.(\d{1,9}))?$/.exec(name)
    if (!m) return null
    const ctx: Ctx = { caller, events: [], deliveries: [] }
    const { space } = this.space(ctx, m[1]!)
    if (!m[2]) return { space: space.id }
    const row = one<{ id: string }>(this.sql, `SELECT id FROM obj_items WHERE space = ? AND number = ?`, space.id, Number(m[2]))
    if (!row) throw new RelayError("not_found", `no topic ${this.host.home()}/#${name}`)
    return { item: row.id }
  }

  /** replays the last `n` events of an item or space to a subscriber as notifications only, as `caller` may see them */
  recentEvents(caller: ObjCaller, target: { item?: string; space?: string }, n: number): ObjEvent[] {
    const space = target.item ? this.itemRow(target.item)?.space : target.space
    if (!space || !this.sees(caller, space)) throw new RelayError("not_found", "no such item or space")
    const rows = target.item
      ? this.sql.all<EventRow>(`SELECT * FROM obj_events WHERE item = ? ORDER BY seq DESC LIMIT ?`, target.item, n)
      : this.sql.all<EventRow>(`SELECT * FROM obj_events WHERE space = ? ORDER BY seq DESC LIMIT ?`, target.space!, n)
    return rows.reverse().map((r) => this.eventFor(caller, this.eventView(r)))
  }

  /** a principal as a caller, as `principalRole` sees it */
  private callerOf(principal: string): ObjCaller {
    const kind = this.host.principal(principal)?.kind === "agent" ? "agent" : "human"
    return { principal, kind, steward: kind !== "agent" && this.host.steward(principal) }
  }

  /** whether `caller` may read the item `id` */
  private readable(caller: ObjCaller, id: string): boolean {
    const row = this.itemRow(id)
    const space = row ? this.spaceById(row.space) : undefined
    return !!space && this.roleOf(caller, space) !== null
  }

  /** the items an event's changes name besides its own: a relation's other end, a project's initiatives */
  private hiddenIn(caller: ObjCaller, changes: ObjEvent["changes"]): Set<string> {
    const out = new Set<string>()
    for (const id of eventRefs(changes)) if (!out.has(id) && !this.readable(caller, id)) out.add(id)
    return out
  }

  /** `text` with the short ids of `hidden` items replaced by the placeholder */
  private hideShortIds(text: string, hidden: Set<string>): string {
    let out = text
    for (const id of hidden) {
      const row = this.itemRow(id)
      const space = row ? this.spaceById(row.space) : undefined
      if (row && space) out = replaceShortId(out, this.shortId(space, row), HIDDEN_ITEM_TEXT)
    }
    return out
  }

  /**
   * an event as `caller` may see it (SPEC 21.7): another item it names that the caller cannot read shows as `{hidden: true}`, and
   * its short id in the summary as the placeholder text; the event itself when it hides nothing
   */
  eventFor(caller: ObjCaller, event: ObjEvent): ObjEvent {
    const hidden = this.hiddenIn(caller, event.changes)
    if (!hidden.size) return event
    return { ...event, changes: hideRefs(event.changes, hidden), summary: this.hideShortIds(event.summary, hidden) }
  }

  private eventView(r: EventRow): ObjEvent {
    return {
      id: r.id,
      space: this.spaceAddress(this.spaceById(r.space)!),
      seq: r.seq,
      at: iso(r.at)!,
      actor: r.actor,
      item: r.item,
      type: r.type,
      changes: json(r.changes, null),
      record: json(r.record, null),
      summary: r.summary,
    }
  }

  private eventsList(ctx: Ctx, p: Params): { events: ObjEvent[]; cursor: string | null; principals: ObjPrincipals } {
    const { space } = this.space(ctx, p.space)
    const after = p.after === undefined || p.after === null ? 0 : Number(p.after)
    if (!Number.isInteger(after) || after < 0) throw new RelayError("invalid_params", "after is a seq")
    const limit = p.limit === undefined ? 100 : Number(p.limit)
    if (!Number.isInteger(limit) || limit < 1 || limit > 500) throw new RelayError("invalid_params", "limit is 1 to 500")
    let rows: EventRow[]
    if (p.item !== undefined) {
      const { item } = this.item(ctx, p.item)
      rows = this.sql.all<EventRow>(
        `SELECT * FROM obj_events WHERE item = ? AND seq > ? AND space = ? ORDER BY seq LIMIT ?`,
        item.id,
        after,
        space.id,
        limit + 1,
      )
    } else rows = this.sql.all<EventRow>(`SELECT * FROM obj_events WHERE space = ? AND seq > ? ORDER BY seq LIMIT ?`, space.id, after, limit + 1)
    const more = rows.length > limit
    const list = rows.slice(0, limit)
    return {
      events: list.map((r) => this.eventFor(ctx.caller, this.eventView(r))),
      cursor: more ? String(list.at(-1)!.seq) : null,
      principals: this.principalMap(list.map((r) => r.actor)),
    }
  }

  /** appends an event, notifies its audience and queues its live emission and messages */
  private event(
    ctx: Ctx,
    space: Space,
    item: ItemRow | null,
    type: ObjEventType,
    changes: Record<string, { from: unknown; to: unknown }> | null,
    record: ObjEvent["record"],
    summary: string,
    actor = ctx.caller.principal,
    mentioned: string[] = [],
    review?: ReturnType<typeof reviewEvent>,
  ): number {
    const now = this.host.now()
    const seq = one<{ seq: number }>(this.sql, `UPDATE obj_spaces SET seq = seq + 1 WHERE id = ? RETURNING seq`, space.id)!.seq
    const id = newId("evt", now)
    const short = cut(summary, 200)
    this.sql.all(
      `INSERT INTO obj_events (space, seq, id, at, actor, item, type, changes, record, summary) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
      space.id,
      seq,
      id,
      now,
      actor,
      item?.id ?? null,
      type,
      changes ? JSON.stringify(changes) : null,
      record ? JSON.stringify(record) : null,
      short,
    )
    const event: ObjEvent = {
      id,
      space: this.spaceAddress(space),
      seq,
      at: iso(now)!,
      actor,
      item: item?.id ?? null,
      type,
      changes,
      record,
      summary: short,
    }
    ctx.events.push({ space: space.id, seq, event, item: item?.id ?? null })
    if (!item || type === "external") return seq
    const audience = this.audience(space, item, type, changes, actor, mentioned, review)
    if (!audience.size) return seq
    const shortId = this.shortId(space, item)
    const loudTo: string[] = []
    for (const [principal, reason] of audience) {
      this.sql.all(
        `INSERT INTO obj_notifs (id, principal, space, item, event, seq, reason, actor, summary, created_at, read_at, snoozed_until, archived_at)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, NULL, NULL)`,
        newId("ntf", now),
        principal,
        space.id,
        item.id,
        id,
        seq,
        reason,
        actor,
        short,
        now,
      )
      this.trimInbox(principal)
      const loud = LOUD.has(type) && (type !== "related" || JSON.stringify(changes).includes('"blocks"'))
      if ((loud || reason === "mention" || principal === review?.status) && this.host.principal(principal)?.kind === "agent") loudTo.push(principal)
    }
    const texts = new Map<string, string[]>()
    for (const principal of loudTo) {
      const hidden = this.hiddenIn(this.callerOf(principal), changes)
      const text = `${shortId} ${hidden.size ? this.hideShortIds(short, hidden) : short}`
      texts.set(text, [...(texts.get(text) ?? []), principal])
    }
    for (const [text, to] of texts)
      ctx.deliveries.push({
        actor,
        to,
        text,
        via: this.itemTopic(space, item),
        obj: { space: this.spaceAddress(space), item: item.id, seq, type },
      })
    return seq
  }

  private audience(
    space: Space,
    item: ItemRow,
    type: ObjEventType,
    changes: Record<string, { from: unknown; to: unknown }> | null,
    actor: string,
    mentioned: string[],
    review?: ReturnType<typeof reviewEvent>,
  ): Map<string, ObjReason> {
    const out = new Map<string, ObjReason>()
    const give = (p: string | null | undefined, r: ObjReason) => {
      if (!p || p === actor || p === "system") return
      const had = out.get(p)
      if (!had || REASON_RANK.indexOf(r) < REASON_RANK.indexOf(had)) out.set(p, r)
    }
    for (const s of this.sql.all<{ principal: string }>(`SELECT principal FROM obj_subs WHERE target IN (?, ?)`, item.id, space.id))
      give(s.principal, "subscribed")
    const reviewState = type === "state" && item.kind === "issue" && item.state !== null && space.st.find((s) => s.id === item.state)?.needs_human === true
    if (type === "state" && (DONE.has(item.state_cat) || reviewState) && space.set.notify_ancestors) {
      const above = pathIds(item.path).filter((x) => x !== item.id)
      if (above.length)
        for (const r of this.sql.all<{ owner: string }>(
          `SELECT owner FROM obj_items WHERE id IN (SELECT value FROM json_each(?)) AND owner IS NOT NULL`,
          JSON.stringify(above),
        ))
          give(r.owner, "ancestor")
    } else if (type === "posted" && space.set.notify_ancestors) {
      const above = pathIds(item.path).filter((x) => x !== item.id)
      if (above.length)
        for (const r of this.sql.all<{ owner: string }>(
          `SELECT owner FROM obj_items WHERE id IN (SELECT value FROM json_each(?)) AND owner IS NOT NULL`,
          JSON.stringify(above),
        ))
          give(r.owner, "ancestor")
    }
    if (review) {
      give(review.reviewer, review.assigned ? "assigned" : "subscribed")
      give(review.requester, "subscribed")
    }
    give(item.agent, "agent")
    give(item.owner, reviewState ? "review" : "owner")
    for (const m of mentioned) give(m, "mention")
    if (type === "assigned" && changes) {
      if (changes.owner?.to) give(changes.owner.to as string, "assigned")
      if (changes.agent?.to) give(changes.agent.to as string, "assigned")
    }
    if (type === "created") {
      if (item.owner && item.owner !== actor) out.set(item.owner, "assigned")
      if (item.agent && item.agent !== actor) out.set(item.agent, "assigned")
    }
    for (const principal of [...out.keys()]) if (!this.principalRole(principal, space)) out.delete(principal)
    return out
  }

  private inbox(ctx: Ctx, p: Params): { notifications: ObjNotification[]; unread: number; cursor: string | null; principals: ObjPrincipals } {
    const limit = p.limit === undefined ? Math.min(50, this.limits.objPageMax) : Number(p.limit)
    if (!Number.isInteger(limit) || limit < 1 || limit > this.limits.objPageMax)
      throw new RelayError("invalid_params", `limit is 1 to ${this.limits.objPageMax}`)
    const now = this.host.now()
    const where = [`principal = ?`, p.archived === true ? `archived_at IS NOT NULL` : `archived_at IS NULL`]
    const args: SqlValue[] = [ctx.caller.principal]
    where.push(`(snoozed_until IS NULL OR snoozed_until <= ?)`)
    args.push(now)
    where.push(`space IN (SELECT value FROM json_each(?))`)
    args.push(JSON.stringify(this.visibleSpaces(ctx.caller, true).map((v) => v.space.id)))
    if (p.unread === true) where.push(`read_at IS NULL`)
    if (p.cursor !== undefined && p.cursor !== null) {
      const [at, seq, id] = cursorValues(p.cursor, 3)
      if (typeof at !== "number" || typeof seq !== "number" || typeof id !== "string")
        throw new RelayError("invalid_params", "unknown or expired cursor: list again from the start")
      where.push(`(created_at < ? OR (created_at = ? AND (seq < ? OR (seq = ? AND id < ?))))`)
      args.push(at, at, seq, seq, id)
    }
    const rows = this.sql.all<NotifRow>(
      `SELECT * FROM obj_notifs WHERE ${where.join(" AND ")} ORDER BY created_at DESC, seq DESC, id DESC LIMIT ?`,
      ...args,
      limit + 1,
    )
    const more = rows.length > limit
    const list = rows.slice(0, limit).filter((r) => {
      const s = this.spaceById(r.space)
      return s && this.roleOf(ctx.caller, s)
    })
    const unread = this.unreadFor(ctx.caller, now)
    const items = new Map<string, ObjNotification["item"]>()
    for (const r of list) {
      if (items.has(r.item)) continue
      const row = this.itemRow(r.item)
      const space = row ? this.spaceById(row.space) : undefined
      items.set(
        r.item,
        row && space
          ? { id: row.id, short_id: this.shortId(space, row), address: this.itemAddress(space, row, space.key), title: row.title }
          : { id: r.item, short_id: "", address: "", title: "" },
      )
    }
    const changesOf = new Map<string, ObjEvent["changes"]>()
    for (const r of list) {
      const e = one<{ changes: string | null }>(this.sql, `SELECT changes FROM obj_events WHERE space = ? AND seq = ?`, r.space, r.seq)
      if (e) changesOf.set(r.event, json(e.changes, null))
    }
    const summaryFor = (r: NotifRow): string => {
      const hidden = this.hiddenIn(ctx.caller, changesOf.get(r.event) ?? null)
      return hidden.size ? this.hideShortIds(r.summary, hidden) : r.summary
    }
    const last = rows.slice(0, limit).at(-1)
    return {
      notifications: list.map((r) => ({
        id: r.id,
        principal: r.principal,
        item: items.get(r.item)!,
        event: r.event,
        seq: r.seq,
        reason: r.reason,
        actor: r.actor,
        summary: summaryFor(r),
        created_at: iso(r.created_at)!,
        read_at: iso(r.read_at),
        snoozed_until: iso(r.snoozed_until),
        archived_at: iso(r.archived_at),
      })),
      unread,
      cursor: more && last ? encodeCursor([last.created_at, last.seq, last.id]) : null,
      principals: this.principalMap(list.map((r) => r.actor)),
    }
  }

  /** a principal's unread count, for the dashboard's `obj_inbox` event */
  unread(principal: string): number {
    return this.unreadFor(this.callerOf(principal), this.host.now())
  }

  /** the unread notifications of a caller at `now`, counting only those of spaces it still sees */
  private unreadFor(caller: ObjCaller, now: number): number {
    let n = 0
    for (const r of this.sql.all<{ space: string; n: number }>(
      `SELECT space, COUNT(*) AS n FROM obj_notifs WHERE principal = ? AND read_at IS NULL AND archived_at IS NULL AND (snoozed_until IS NULL OR snoozed_until <= ?) GROUP BY space`,
      caller.principal,
      now,
    )) {
      const space = this.spaceById(r.space)
      if (space && this.roleOf(caller, space)) n += r.n
    }
    return n
  }

  private inboxMark(ctx: Ctx, p: Params): { updated: number } {
    const actions = ["read", "archived", "snooze_until"].filter((k) => p[k] !== undefined)
    if (actions.length !== 1) throw new RelayError("invalid_params", "mark read, archived or snooze_until, exactly one")
    const now = this.host.now()
    let set: string
    const setArgs: SqlValue[] = []
    if (p.read !== undefined) {
      if (typeof p.read !== "boolean") throw new RelayError("invalid_params", "read is a boolean")
      set = p.read ? `read_at = IFNULL(read_at, ?)` : `read_at = NULL`
      if (p.read) setArgs.push(now)
    } else if (p.archived !== undefined) {
      if (typeof p.archived !== "boolean") throw new RelayError("invalid_params", "archived is a boolean")
      set = p.archived ? `archived_at = IFNULL(archived_at, ?)` : `archived_at = NULL`
      if (p.archived) setArgs.push(now)
    } else {
      const until = p.snooze_until === null ? null : instant(p.snooze_until)
      set = `snoozed_until = ?`
      setArgs.push(until)
    }
    const where = [`principal = ?`]
    const args: SqlValue[] = [ctx.caller.principal]
    if (p.ids !== undefined) {
      if (!Array.isArray(p.ids) || p.ids.length > 500) throw new RelayError("invalid_params", "ids is a list of at most 500 notification ids")
      where.push(`id IN (SELECT value FROM json_each(?))`)
      args.push(JSON.stringify(p.ids))
    } else if (p.all === true) {
      if (p.before !== undefined) {
        if (typeof p.before === "number") {
          where.push(`seq <= ?`)
          args.push(p.before)
        } else {
          where.push(`created_at <= ?`)
          args.push(instant(p.before))
        }
      }
    } else throw new RelayError("invalid_params", "name ids or all")
    if (p.snooze_until !== undefined && p.snooze_until !== null) {
      if (p.ids !== undefined) {
        if (one(this.sql, `SELECT 1 AS n FROM obj_notifs WHERE ${where.join(" AND ")} AND archived_at IS NOT NULL LIMIT 1`, ...args))
          throw new RelayError("invalid_params", "an archived notification is not snoozed")
      } else where.push(`archived_at IS NULL`)
    }
    const rows = this.sql.all<{ id: string; space: string }>(
      `UPDATE obj_notifs SET ${set} WHERE ${where.join(" AND ")} RETURNING id, space`,
      ...setArgs,
      ...args,
    )
    for (const r of rows) ctx.touched?.add(r.space)
    return { updated: rows.length }
  }

  // ---------------------------------------------------------------- decisions, asks, wakes and side chats (C2)

  /** the endpoint a wake reaches: the lane that did the work when it was handed back up or the current agent is gone, else the current agent */
  wakeTarget(item: Pick<ItemRow, "agent" | "last_agent"> & { id?: string }, upto?: number): string | null {
    if (
      item.last_agent &&
      (!item.agent ||
        this.host.ancestors(item.last_agent).includes(item.agent) ||
        (upto === undefined && this.gone(item.agent)) ||
        this.releasedFrom(item, upto))
    )
      return item.last_agent
    return item.agent
  }

  /** whether an endpoint is gone: retired, or no longer addressable */
  private gone(ep: string): boolean {
    return this.host.endpoint(ep)?.retired === true || !this.host.principal(ep)?.address
  }

  /** the `changes` of an item's `assigned` events up to `upto`, newest first, a page at a time, until `pick` answers */
  private newestAssignment<T>(item: string, upto: number, pick: (changes: Params) => T | undefined): T | undefined {
    let before = upto + 1
    for (;;) {
      const rows = this.sql.all<{ seq: number; changes: string | null }>(
        `SELECT seq, changes FROM obj_events WHERE item = ? AND seq < ? AND type = 'assigned' ORDER BY seq DESC LIMIT 200`,
        item,
        before,
      )
      for (const row of rows) {
        before = row.seq
        const found = pick(json<Params>(row.changes, {}))
        if (found !== undefined) return found
      }
      if (rows.length < 200) return undefined
    }
  }

  /** whether the item's agent took it from `last_agent` by a release: a lane that ended handed it up, and the lane is gone now */
  private releasedFrom(item: Pick<ItemRow, "agent" | "last_agent"> & { id?: string }, upto = Number.MAX_SAFE_INTEGER): boolean {
    if (!item.id || !item.last_agent || this.host.principal(item.last_agent)?.address) return false
    const change = this.newestAssignment(item.id, upto, (c) => (c.agent ? (c.agent as { from: unknown; to: unknown }) : undefined))
    return change?.from === item.last_agent && change?.to === item.agent
  }

  /** an item's previous agent as of an event: the agent the newest change of agent up to it moved away from */
  private lastAgentAt(item: string, seq: number): string | null {
    return (
      this.newestAssignment(item, seq, (c) => {
        const from = (c.agent as { from?: unknown } | undefined)?.from
        return typeof from === "string" ? from : undefined
      }) ?? null
    )
  }

  /** how a wake would reach an endpoint */
  private wakeable(state: ObjEndpointState | null): "awake" | "waking" | "sleeping" | "unwakeable" {
    if (!state || state.retired || state.declined === "unresumable" || state.declined === "gone") return "unwakeable"
    if (state.waking) return "waking"
    if (state.presence === "online") return "awake"
    if (state.presence === "idle" || state.presence === "hibernated" || state.revivable || state.wake) return "sleeping"
    return state.stale ? "unwakeable" : "sleeping"
  }

  /** the decision context; `asOf` (internal, for a side chat's seed) leaves out what came after that event */
  private context(ctx: Ctx, p: Params, asOf?: { seq: number; at: number }): Params {
    const found = this.item(ctx, p.item)
    const eventsN = p.events === undefined ? 20 : Number(p.events)
    const relatedN = p.related === undefined ? 20 : Number(p.related)
    if (!Number.isInteger(eventsN) || eventsN < 1 || eventsN > 100) throw new RelayError("invalid_params", "events is 1 to 100")
    if (!Number.isInteger(relatedN) || relatedN < 1 || relatedN > 50) throw new RelayError("invalid_params", "related is 1 to 50")
    this.maintain(ctx, found.space)
    const item = this.itemRow(found.item.id)!
    const space = this.spaceById(found.space.id)!
    const anchor = asOf?.seq ?? Number.MAX_SAFE_INTEGER
    const atAnchor = (t: string) => (asOf ? ` AND ${recordedBy(t)}` : "")
    const anchorArgs = asOf ? [anchor, anchor] : []
    const view = this.views([item], ctx.caller, { body: true, reviews: !asOf && p.reviews === true })[0]! as ObjItemView & Params
    if (asOf) {
      const later: { seq: number; changes: string | null; record: string | null }[] = []
      for (let before = Number.MAX_SAFE_INTEGER; ; ) {
        const page = this.sql.all<{ seq: number; changes: string | null; record: string | null }>(
          `SELECT seq, changes, record FROM obj_events WHERE item = ? AND seq > ? AND seq < ? ORDER BY seq DESC LIMIT 5000`,
          item.id,
          asOf.seq,
          before,
        )
        later.push(...page)
        if (page.length < 5000) break
        before = page.at(-1)!.seq
      }
      for (const e of later)
        for (const [field, change] of Object.entries(json<Record<string, { from: unknown; to?: unknown }>>(e.changes, {})))
          if (field === "external") {
            if (e.record === null) view.external = rewound(view.external, change)
          } else if (field === "initiatives" && Array.isArray(view.initiatives)) {
            const from = Array.isArray(change.from) ? change.from : []
            const to = Array.isArray(change.to) ? change.to : []
            const kept = view.initiatives.filter((id) => !to.includes(id) || from.includes(id))
            view.initiatives = [...kept, ...from.filter((id) => !kept.includes(id))]
          } else if (field in view && field !== "id") view[field] = change.from
      view.external = withKey(view.external, view.ext_key ?? null)
      for (const field of AS_OF_DERIVED) delete view[field]
      if (Array.isArray(view.initiatives)) view.initiatives = view.initiatives.filter((id) => typeof id === "string" && this.readable(ctx.caller, id))
      const was = view.kind === "issue" ? space.st.find((x) => x.id === view.state)?.category : STATUS_CAT[view.status as ObjStatus]
      if (was) view.state_category = was
      else delete (view as Params).state_category
    }
    const then = asOf ? { ...item, agent: (view.agent as string | null) ?? null, last_agent: this.lastAgentAt(item.id, asOf.seq) } : item
    const owner = asOf ? ((view.owner as string | null | undefined) ?? null) : item.owner
    const principals = new Set<string | null>([owner, then.agent, then.last_agent, item.creator])
    const target = this.wakeTarget(then, asOf?.seq)
    const state = target ? this.host.endpoint(target) : null
    const agents = [then.agent, then.last_agent].filter((x): x is string => !!x)
    let question: Params | null = null
    const asked = agents.length
      ? one<{ id: string; author: string; body: string; created_at: number }>(
          this.sql,
          `SELECT id, author, body, created_at FROM obj_comments c WHERE item = ? AND kind = 'question' AND deleted_at IS NULL${atAnchor("c")}
           AND author IN (SELECT value FROM json_each(?)) ORDER BY created_at DESC, id DESC LIMIT 1`,
          item.id,
          ...anchorArgs,
          JSON.stringify(agents),
        )
      : undefined
    if (asked) {
      const askedSeq =
        one<{ s: number | null }>(
          this.sql,
          `SELECT MIN(seq) AS s FROM obj_events WHERE item = ? AND length(replace(record, '"id":"' || ? || '"', '')) < length(record)`,
          item.id,
          asked.id,
        )?.s ?? 0
      let answered = false
      for (let after = ""; !answered; ) {
        const authors = this.sql.all<{ author: string }>(
          `SELECT DISTINCT author FROM obj_comments c WHERE item = ? AND deleted_at IS NULL AND kind IN ('comment', 'decision', 'ask')
           AND author NOT IN (SELECT value FROM json_each(?)) AND author > ?
           AND (SELECT MIN(e.seq) FROM obj_events e WHERE e.item = c.item AND length(replace(e.record, '"id":"' || c.id || '"', '')) < length(e.record)) BETWEEN ? AND ?
           ORDER BY author LIMIT 100`,
          item.id,
          JSON.stringify(agents),
          after,
          askedSeq + 1,
          anchor,
        )
        for (const r of authors) {
          after = r.author
          const kind = this.host.principal(r.author)?.kind
          if (kind === "human" || kind === "member") {
            answered = true
            break
          }
        }
        if (authors.length < 100) break
      }
      if (!answered) question = { text: asked.body, kind: "question", by: asked.author, at: iso(asked.created_at), comment: asked.id }
    }
    if (!question && !asOf && state?.status && (state.status.state === "blocked" || state.status.state === "waiting") && target)
      question = { text: state.status.note, kind: "status", by: target, at: state.status_at }
    const stateNow = asOf ? (view.state as string | null) : item.state
    if (!question && item.kind === "issue" && space.st.find((x) => x.id === stateNow)?.needs_human)
      question = { text: this.stateOf(space, stateNow).name, kind: "state", by: then.agent ?? item.creator, at: iso(asOf ? asOf.at : item.updated_at) }
    const lastComment = one<{ kind: string; body: string; author: string; created_at: number }>(
      this.sql,
      `SELECT kind, body, author, created_at FROM obj_comments c WHERE item = ? AND kind IN ('handback', 'answer') AND deleted_at IS NULL${atAnchor("c")}
       ORDER BY created_at DESC, id DESC LIMIT 1`,
      item.id,
      ...anchorArgs,
    )
    const lastUpdate = one<RecordRow>(
      this.sql,
      `SELECT * FROM obj_records r WHERE item = ? AND type = 'update'${atAnchor("r")} ORDER BY created_at DESC, id DESC LIMIT 1`,
      item.id,
      ...anchorArgs,
    )
    let last: Params | null = null
    if (lastComment && (!lastUpdate || lastComment.created_at >= lastUpdate.created_at))
      last = { kind: lastComment.kind, text: lastComment.body, by: lastComment.author, at: iso(lastComment.created_at) }
    else if (lastUpdate) {
      const d = json<{ body: string; health: ObjHealth }>(lastUpdate.data, { body: "", health: "on_track" })
      last = { kind: "update", text: d.body, by: lastUpdate.created_by, at: iso(lastUpdate.created_at), health: d.health }
    }
    if (last) principals.add(last.by as string)
    if (question) principals.add(question.by as string)
    const prLinks = this.sql
      .all<Parameters<Objectives["linkView"]>[0]>(
        `SELECT * FROM obj_links l WHERE item = ? AND kind = 'pr' AND removed_at IS NULL${atAnchor("l")} ORDER BY updated_at DESC, id DESC LIMIT ?`,
        item.id,
        ...anchorArgs,
        this.limits.objLinksMax,
      )
      .map((l) => this.linkView(l) as Params & { id: string })
    const prs = this.withExternal(prLinks, "link")
    const activity = this.sql
      .all<EventRow>(`SELECT * FROM obj_events WHERE item = ? AND seq <= ? ORDER BY seq DESC LIMIT ?`, item.id, anchor, eventsN)
      .map((e) => this.eventFor(ctx.caller, this.eventView(e)))
    for (const e of activity) principals.add(e.actor)
    const seen = new Set(this.visibleSpaces(ctx.caller, true).map((v) => v.space.id))
    const related: { row: ItemRow; relation: string }[] = []
    let hidden = 0
    const visited = new Set<string>()
    const addRel = (id: string | null, relation: string) => {
      if (!id || id === item.id || visited.has(id)) return
      visited.add(id)
      const row = this.itemRow(id)
      if (!row) return
      if (!seen.has(row.space)) {
        hidden++
        return
      }
      if (related.length < relatedN) related.push({ row, relation })
    }
    for (const r of this.sql.all<{ type: string; src: string; dst: string }>(
      `SELECT type, src, dst FROM obj_relations WHERE (src = ? OR dst = ?) AND removed_at IS NULL ORDER BY created_at, id LIMIT 200`,
      item.id,
      item.id,
    )) {
      const other = r.src === item.id ? r.dst : r.src
      addRel(other, r.type === "blocks" && r.dst === item.id ? "blocked_by" : r.type)
      if (r.type === "blocks" && r.dst === item.id)
        for (const b of this.sql.all<{ src: string }>(
          `SELECT src FROM obj_relations WHERE dst = ? AND type = 'blocks' AND removed_at IS NULL ORDER BY created_at, id LIMIT 20`,
          other,
        ))
          addRel(b.src, "blocked_by")
    }
    addRel(item.parent, "parent")
    for (const c of this.sql.all<{ id: string }>(
      `SELECT id FROM obj_items WHERE parent = ? AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL ORDER BY rank, id LIMIT ?`,
      item.id,
      relatedN,
    ))
      addRel(c.id, "child")
    if (asOf) {
      related.length = 0
      hidden = 0
    }
    const relatedViews = this.views(
      related.map((r) => r.row),
      ctx.caller,
      { body: false, reviews: !asOf && p.reviews === true },
    ).map((v, i) => ({ ...v, relation: related[i]!.relation }))
    for (const v of [view, ...relatedViews]) principals.add(v.review?.latest?.reviewer ?? null).add(v.review?.latest?.requested_by ?? null)
    const decision = (
      this.items(ctx, {
        space: space.id,
        view: "decisions",
        reviews: !asOf && p.reviews === true,
        filter: { field: "item", op: "eq", value: item.id },
        limit: 1,
      }) as { items: ObjItemView[] }
    ).items[0]
    if (asOf)
      return {
        item: view,
        reason: null,
        question,
        last_update: last,
        prs,
        activity,
        related: [],
        related_hidden: 0,
        agent: target ? { principal: pastPrincipal(this.principalMap([target])[target]) } : null,
        chats: [],
        principals: Object.fromEntries(Object.entries(this.principalMap(principals)).map(([k, v]) => [k, pastPrincipal(v)!])),
      }
    return {
      item: view,
      reason: decision?.decision_reason ?? null,
      question,
      last_update: last,
      prs,
      checks_failing: prs.filter((l) => (l.meta as Params)?.checks === "fail").length,
      review_pending: prs.filter((l) => (l.meta as Params)?.review === "pending" || (l.meta as Params)?.review === "changes_requested").length,
      activity,
      related: relatedViews,
      related_hidden: hidden,
      agent:
        target && state
          ? {
              principal: this.principalMap([target])[target],
              presence: state.presence,
              status: state.status ? { state: state.status.state, note: state.status.note } : null,
              revivable: state.revivable,
              hibernated: state.presence === "hibernated",
              wake: state.wake,
              title: state.title,
              machine: state.machine,
              wakeable: this.wakeable(state),
            }
          : target
            ? {
                principal: this.principalMap([target])[target],
                presence: "offline",
                status: null,
                revivable: false,
                hibernated: false,
                wake: null,
                title: null,
                machine: null,
                wakeable: "unwakeable",
              }
            : null,
      chats: this.chatList(ctx, item.id, space),
      principals: this.principalMap(principals),
    }
  }

  /**
   * whether the caller may wake or, with `ask`, ask through an item: its owner, a human member, or an agent with authority over the target
   * (or, to ask, the target itself); a guest only asks
   */
  private mayReach(ctx: Ctx, role: ObjRole, item: ItemRow, target: string | null, ask = false): boolean {
    if (ctx.caller.readOnly) return false
    if (role === "guest" && !ask) return false
    if (ctx.caller.kind !== "agent") return role !== "guest" || item.owner === ctx.caller.principal
    return (
      (target !== null && ((ask && target === ctx.caller.principal) || this.host.authority(ctx.caller.principal, target))) ||
      item.owner === ctx.caller.principal
    )
  }

  /**
   * stores an ask's comment and answers what the host sends: the host passes the message through its ordinary send path (every send check
   * and the judge) and reports it with {@link askSent}
   */
  private ask(ctx: Ctx, p: Params): Params {
    const { item, space, role } = this.item(ctx, p.item)
    const target = this.wakeTarget(item)
    if (!this.mayReach(ctx, role, item, target, true)) throw new RelayError("scope_refused", `you may not ask through ${this.shortId(space, item)}`)
    if (!target || !this.host.principal(target)?.address) throw new RelayError("invalid_params", `${this.shortId(space, item)} has no agent to ask`)
    const body = str(p.text, "text", 16_384)
    if (bytes(body) > 16_384) throw new RelayError("too_large", "text is at most 16384 bytes")
    this.scan(body)
    const now = this.host.now()
    const comment = this.insertComment(space, item, ctx.caller.principal, body, null, "ask", now)
    this.event(ctx, this.spaceById(space.id)!, item, "asked", null, { type: "comment", id: comment.id }, `asked ${this.nameOf(target)}: ${cut(body, 140)}`)
    const fresh = this.spaceById(space.id)!
    return {
      ask: this.withExternal([this.commentView(comment) as Params & { id: string }], "comment")[0],
      answer: null,
      pending: true,
      send: {
        to: target,
        address: this.host.principal(target)!.address,
        text: `${this.shortId(space, item)} question from ${this.nameOf(ctx.caller.principal)}: ${body}`,
        thread: `obj:${item.id}`,
        via: this.itemTopic(space, item),
        obj: { space: this.spaceAddress(space), item: item.id, seq: fresh.seq, type: "asked" },
        comment: comment.id,
      },
    }
  }

  private finishSend(caller: string, key: string, op: string, result: Params | null): { status: string } {
    return this.tx(() => {
      const cutoff = this.host.now() - IDEMPOTENCY_MS
      const match = `caller = ? AND client_id = ? AND op_id = ? AND created_at > ?`
      const args = [caller, key, op, cutoff]
      const read = () =>
        one<{ send_state: string; result: string; spaces: string | null }>(this.sql, `SELECT send_state, result, spaces FROM obj_idem WHERE ${match}`, ...args)
      const seen = read()
      if (!seen) return { status: "stale" }
      const saved = json<Params>(seen.result, {})
      const conflict = () => new RelayError("invalid_params", "the finish does not match the saved send")
      if (seen.send_state === "stored") {
        if (!equalJson(saved, result)) throw conflict()
        return { status: "stored" }
      }
      const planned = `${match} AND send_state = 'planned' RETURNING op_id`
      if (result === null) {
        if (!("seq" in saved)) throw conflict()
        if (one(this.sql, `DELETE FROM obj_idem WHERE ${planned}`, ...args)) return { status: "forgotten" }
      } else {
        if (isObj(saved.ask) ? !isObj(result.ask) || saved.ask.id !== result.ask.id : saved.seq !== result.seq) throw conflict()
        if (
          one(
            this.sql,
            `UPDATE obj_idem SET send_state = 'stored', result = ?, spaces = ? WHERE ${planned}`,
            JSON.stringify(result),
            this.finishSpaces(seen.spaces, result),
            ...args,
          )
        )
          return { status: "stored" }
      }
      const current = read()
      if (!current) return { status: "stale" }
      if (current.send_state === "stored" && equalJson(json(current.result, null), result)) return { status: "stored" }
      throw conflict()
    })
  }

  private finishSpaces(spaces: string | null, result: unknown): string | null {
    const known = idemSpaces(spaces)
    return known ? idemSpacesText([...new Set([...known, ...this.spacesNamed(result)])]) : spaces
  }

  /** replaces the result a caller's `client_id` answers with, once the host finished the call (an ask or chat turn it sent); null forgets it */
  idemStore(caller: string, clientId: unknown, result: unknown): void {
    if (typeof clientId !== "string") return
    if (result === null) {
      this.sql.all(`DELETE FROM obj_idem WHERE caller = ? AND client_id = ? AND op_id IS NULL`, caller, clientId)
      return
    }
    const seen = one<{ spaces: string | null }>(this.sql, `SELECT spaces FROM obj_idem WHERE caller = ? AND client_id = ? AND op_id IS NULL`, caller, clientId)
    if (!seen) return
    const spaces = this.finishSpaces(seen.spaces, result)
    this.sql.all(
      `UPDATE obj_idem SET result = ?, spaces = ? WHERE caller = ? AND client_id = ? AND op_id IS NULL`,
      JSON.stringify(result),
      spaces,
      caller,
      clientId,
    )
  }

  /** whether an ask already has its answer */
  private askAnswered(comment: string): boolean {
    return !!one(this.sql, `SELECT id FROM obj_comments WHERE reply_to = ? AND kind = 'answer' LIMIT 1`, comment)
  }

  /**
   * an ask's message was sent, so answers to it are stored; or its send was refused, which the comment keeps. A repeated report keeps
   * the first one's mapping and deadline, and an answered ask takes none
   */
  askSent(comment: string, result: { message: string; to?: string | undefined } | { error: string }): void {
    const c = one<{ item: string; author: string; created_at: number }>(
      this.sql,
      `SELECT item, author, created_at FROM obj_comments WHERE id = ? AND kind = 'ask'`,
      comment,
    )
    if (!c) return
    const now = this.host.now()
    if (one(this.sql, `SELECT 1 AS one FROM obj_asks WHERE comment = ?`, comment) || c.created_at + 7 * 86_400_000 < now || this.askAnswered(comment)) return
    if ("error" in result) {
      this.sql.all(`UPDATE obj_comments SET error = ? WHERE id = ?`, cut(result.error, 200), comment)
      return
    }
    this.sql.all(`UPDATE obj_comments SET error = NULL WHERE id = ?`, comment)
    const row = this.itemRow(c.item)
    this.sql.all(
      `INSERT OR IGNORE INTO obj_asks (message, item, comment, asker, target, created_at, expires_at) VALUES (?, ?, ?, ?, ?, ?, ?)`,
      result.message,
      c.item,
      comment,
      c.author,
      result.to ?? (row ? (this.wakeTarget(row) ?? "") : ""),
      now,
      now + 7 * 86_400_000,
    )
  }

  /** an agent's reply to an `obj_ask` message, stored as its answer; false when the message was no open ask */
  answered(message: string, from: string, body: string): boolean {
    const ask = one<{ item: string; comment: string; target: string }>(
      this.sql,
      `SELECT item, comment, target FROM obj_asks WHERE message = ? AND expires_at >= ?`,
      message,
      this.host.now(),
    )
    if (!ask || ask.target !== from) return false
    if (this.askAnswered(ask.comment)) {
      this.sql.all(`DELETE FROM obj_asks WHERE message = ?`, message)
      return false
    }
    const row = this.itemRow(ask.item)
    const space = row ? this.spaceById(row.space) : undefined
    if (!row || !space) return false
    const ctx: Ctx = { caller: { principal: from, kind: "agent", steward: false }, events: [], deliveries: [], inTx: true }
    const answer = this.insertComment(space, row, from, cut(body, BODY_BYTES), ask.comment, "answer", this.host.now())
    this.sql.all(`DELETE FROM obj_asks WHERE message = ?`, message)
    this.event(ctx, space, row, "answered", null, { type: "comment", id: answer.id }, `answered: ${cut(body.replace(/\s+/g, " "), 140)}`, from)
    this.deliver(ctx)
    this.emit(ctx)
    return true
  }

  /** the answer to an ask, once it came, for a caller who may still see its item */
  askAnswer(caller: ObjCaller, askComment: string): Params | null {
    const row = one<Parameters<Objectives["commentView"]>[0] & { space: string }>(
      this.sql,
      `SELECT * FROM obj_comments WHERE reply_to = ? AND kind = 'answer' ORDER BY created_at LIMIT 1`,
      askComment,
    )
    const space = row ? this.spaceById(row.space) : undefined
    if (!row || !space || !this.roleOf(caller, space)) return null
    return this.withExternal([this.commentView(row) as Params & { id: string }], "comment")[0]!
  }

  private insertComment(space: Space, item: ItemRow, author: string, body: string, reply: string | null, kind: string, now: number) {
    const id = newId("cmt", now)
    this.sql.all(
      `INSERT INTO obj_comments (id, space, item, author, body, reply_to, created_at, edited_at, deleted_at, kind) VALUES (?, ?, ?, ?, ?, ?, ?, NULL, NULL, ?)`,
      id,
      space.id,
      item.id,
      author,
      body,
      reply,
      now,
      kind,
    )
    return { id, item: item.id, author, body, reply_to: reply, created_at: now, edited_at: null, deleted_at: null, kind, error: null as string | null }
  }

  private wakeCall(ctx: Ctx, p: Params): Params {
    const { item, space, role } = this.item(ctx, p.item)
    const target = this.wakeTarget(item)
    if (!this.mayReach(ctx, role, item, target)) throw new RelayError("scope_refused", `you may not wake the lane of ${this.shortId(space, item)}`)
    const note = p.note === undefined ? "" : str(p.note, "note", 2048, { empty: true })
    this.scan(note)
    if (p.fresh !== undefined && p.fresh !== true) throw new RelayError("invalid_params", "fresh is true")
    return this.wake(ctx, space, item, "explicit", note, p.fresh === true, true)
  }

  /**
   * wakes an item's lane: a request to its wake target through the existing wake paths, or a fresh lane asked of the nearest live ancestor
   * agent when the target cannot be woken; rate-limited per item and caller
   */
  private wake(ctx: Ctx, space: Space, item: ItemRow, reason: string, note: string, fresh: boolean, explicit: boolean, review = false): Params {
    const now = this.host.now()
    const recent = one<{ minute: number; hour: number; last: number | null }>(
      this.sql,
      `SELECT SUM(at > ?) AS minute, COUNT(*) AS hour, MAX(at) AS last FROM obj_wakes WHERE item = ? AND at > ? AND outcome != 'throttled'`,
      now - WAKE_DEBOUNCE_MS,
      item.id,
      now - 3_600_000,
    )!
    const byCaller = one<{ n: number }>(
      this.sql,
      `SELECT COUNT(*) AS n FROM obj_wakes WHERE by = ? AND at > ? AND outcome != 'throttled'`,
      ctx.caller.principal,
      now - 3_600_000,
    )!.n
    const target = this.wakeTarget(item)
    if (review && target) this.withhold(ctx, target, item.id)
    const limited = (recent.minute ?? 0) > 0 || recent.hour >= WAKES_PER_HOUR || byCaller >= WAKES_PER_CALLER_HOUR
    this.sql.all(`DELETE FROM obj_wakes WHERE at < ?`, now - 86_400_000)
    if (limited) {
      if (explicit) {
        const retry = recent.minute ? Math.ceil(((recent.last ?? now) + WAKE_DEBOUNCE_MS - now) / 1000) : 60
        throw new RelayError("rate_limited", `${this.shortId(space, item)} was woken a moment ago`, Math.max(1, retry))
      }
      this.sql.all(`INSERT INTO obj_wakes (item, at, by, reason, outcome) VALUES (?, ?, ?, ?, 'throttled')`, item.id, now, ctx.caller.principal, reason)
      if (target) this.withhold(ctx, target, item.id)
      this.event(
        ctx,
        this.spaceById(space.id)!,
        this.itemRow(item.id)!,
        "woke",
        { wake: { from: null, to: { reason, target, outcome: "throttled" } } },
        null,
        `held back a wake (${reason.replace("_", " ")})`,
        review ? ctx.caller.principal : "system",
      )
      return { outcome: "throttled", target }
    }
    const state = target ? this.host.endpoint(target) : null
    const wakeable = this.wakeable(state)
    let outcome: string
    let dispatch: (() => StatusResult | { id: string }) | undefined
    let message: string | undefined
    let to: string | undefined
    if (!target || fresh || wakeable === "unwakeable" || !this.principalRole(target, space)) {
      if (!explicit && !fresh) {
        this.needsLane(ctx, space, item, "needs a fresh lane")
        outcome = "fresh"
      } else {
        const lane = this.freshLane(ctx, space, item, note)
        outcome = "fresh"
        to = lane ?? undefined
      }
    } else if (review && wakeable === "awake") {
      dispatch = () =>
        this.host.deliver({
          actor: ctx.caller.principal,
          to: [target],
          text: `${this.shortId(space, item)} sent back for changes`,
          via: this.itemTopic(space, item),
          obj: { space: this.spaceAddress(space), item: item.id, seq: space.seq + 1, type: "woke" },
        })
      outcome = "live"
    } else {
      const send = () =>
        this.host.request({
          actor: ctx.caller.principal,
          to: target,
          kind: "request",
          text: `${this.shortId(space, item)} woken: ${reason === "explicit" ? `by ${this.nameOf(ctx.caller.principal)}` : reason.replace("_", " ")}${note ? `\n${note}` : ""}\n${this.itemAddress(space, item, space.key)}: read it with obj_context`,
          thread: `obj:${item.id}`,
          via: this.itemTopic(space, item),
          obj: { space: this.spaceAddress(space), item: item.id, seq: space.seq + 1, type: "woke" },
          strict: explicit,
        })
      if (review) dispatch = send
      else {
        message = send().id
        this.withhold(ctx, target, item.id)
      }
      outcome = wakeable === "awake" ? "live" : state?.presence === "offline" && !state.wake && !state.revivable ? "queued" : "waking"
    }
    const result = { outcome, target, ...(message ? { message } : {}), ...(to ? { to } : {}) }
    const changes = { wake: { from: null, to: { reason, target, outcome } } }
    const row = one<{ rowid: number }>(
      this.sql,
      "INSERT INTO obj_wakes (item, at, by, reason, outcome) VALUES (?, ?, ?, ?, ?) RETURNING rowid",
      item.id,
      now,
      ctx.caller.principal,
      reason,
      outcome,
    )!
    const seq = this.event(
      ctx,
      this.spaceById(space.id)!,
      this.itemRow(item.id)!,
      "woke",
      changes,
      null,
      review
        ? "Independent review sent work back"
        : `${outcome === "fresh" ? "asked for a fresh lane" : `woke ${target ? this.nameOf(target) : "the lane"}`} (${reason.replace("_", " ")})`,
      explicit || review ? ctx.caller.principal : "system",
    )
    if (target && dispatch) {
      const send = dispatch
      ctx.deliveries.push(() => {
        const current = this.itemRow(item.id)
        const eligible = current && this.wakeTarget(current) === target && this.principalRole(target, this.spaceById(space.id)!)
        if (eligible && reviewDispatch(send) !== false) return true
        result.outcome = changes.wake.to.outcome = "skipped"
        this.sql.all("UPDATE obj_wakes SET outcome = 'skipped' WHERE rowid = ?", row.rowid)
        this.sql.all("UPDATE obj_events SET changes = ? WHERE space = ? AND seq = ?", JSON.stringify(changes), space.id, seq)
        return false
      })
    }
    return result
  }

  /** drops a target from this change's pending event messages: a wake held back must not wake it, and one sent already carries the news */
  private withhold(ctx: Ctx, target: string, item: string, mark = ctx.deliveryMark ?? 0): void {
    for (const d of ctx.deliveries.slice(mark)) if (typeof d !== "function" && d.obj.item === item) d.to = d.to.filter((p) => p !== target)
    ctx.deliveries = [...ctx.deliveries.slice(0, mark), ...ctx.deliveries.slice(mark).filter((d) => typeof d === "function" || d.to.length)]
  }

  /** asks the nearest live agent above the item for a fresh lane on it; without one, its owner and the space's admins are told */
  private freshLane(ctx: Ctx, space: Space, item: ItemRow, note: string): string | null {
    const above = pathIds(item.path)
      .filter((id) => id !== item.id)
      .reverse()
    for (const id of above) {
      const row = this.itemRow(id)
      if (!row?.agent) continue
      const st = this.host.endpoint(row.agent)
      if (!st || st.retired || (st.presence !== "online" && st.presence !== "idle") || !this.principalRole(row.agent, space)) continue
      try {
        this.host.request({
          actor: ctx.caller.principal,
          to: row.agent,
          kind: "request",
          text: `${this.shortId(space, item)} needs a fresh lane: ${item.title}\n${this.itemAddress(space, item, space.key)}${note ? `\n${note}` : ""}\nSpawn one with the grant objective {item: "${this.shortId(space, item)}"}; obj_context has its history and last hand-back.`,
          thread: `obj:${item.id}`,
          via: this.itemTopic(space, item),
          obj: { space: this.spaceAddress(space), item: item.id, seq: space.seq + 1, type: "woke" },
          strict: false,
        })
        return row.agent
      } catch (error) {
        if (!(error instanceof RelayError) || error.code === "unavailable") throw error
      }
    }
    this.needsLane(ctx, space, item, "needs a fresh lane")
    return null
  }

  private needsLane(ctx: Ctx, space: Space, item: ItemRow, summary: string): void {
    const now = this.host.now()
    const admins = this.sql
      .all<{ principal: string }>(`SELECT principal FROM obj_members WHERE space = ? AND role = 'admin'`, space.id)
      .map((r) => r.principal)
      .filter((p) => this.host.principal(p)?.kind !== "agent")
    for (const principal of new Set([item.owner, ...admins].filter((x): x is string => !!x))) {
      if (!this.principalRole(principal, space)) continue
      this.sql.all(
        `INSERT INTO obj_notifs (id, principal, space, item, event, seq, reason, actor, summary, created_at, read_at, snoozed_until, archived_at)
         VALUES (?, ?, ?, ?, '', ?, 'review', ?, ?, ?, NULL, NULL, NULL)`,
        newId("ntf", now),
        principal,
        space.id,
        item.id,
        this.spaceById(space.id)!.seq,
        ctx.caller.principal,
        summary,
        now,
      )
      this.trimInbox(principal)
    }
  }

  /** keeps a principal's inbox within `objInboxMax`, dropping read notifications first, then the oldest */
  private trimInbox(principal: string): void {
    const over = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM obj_notifs WHERE principal = ?`, principal)!.n - this.limits.objInboxMax
    if (over > 0)
      this.sql.all(
        `DELETE FROM obj_notifs WHERE id IN (SELECT id FROM obj_notifs WHERE principal = ? ORDER BY read_at IS NULL, created_at, id LIMIT ?)`,
        principal,
        over,
      )
  }

  /** an implicit wake after a change; a storage failure fails the change, any other refusal leaves it be */
  private implicitWake(ctx: Ctx, space: Space, item: ItemRow, reason: string, review = false): Params | undefined {
    const target = this.wakeTarget(item)
    try {
      if (!review) {
        if (target === ctx.caller.principal) return
        if (!target || !this.principalRole(target, space)) {
          if (reason === "comment") return
        } else if (this.host.endpoint(target)?.presence === "online" && reason !== "pr") return
      }
      const wake = this.wake(ctx, space, item, reason, "", false, false, review)
      return review ? wake : { target, outcome: wake.outcome }
    } catch (error) {
      if (review || !(error instanceof RelayError) || error.code === "unavailable") throw error
    }
  }

  // side chats

  private chatRow(ctx: Ctx, id: unknown, owner: boolean): ChatRow {
    if (typeof id !== "string") throw new RelayError("invalid_params", "chat is a chat id")
    const row = one<ChatRow>(this.sql, `SELECT * FROM obj_chats WHERE id = ?`, id)
    const space = row ? this.spaceById(row.space) : undefined
    const role = space ? this.roleOf(ctx.caller, space) : null
    if (!row || !role) throw new RelayError("not_found", `no chat ${id}`)
    if (owner && row.started_by !== ctx.caller.principal && role !== "admin") throw new RelayError("not_found", `no chat ${id}`)
    ctx.touched?.add(row.space)
    return row
  }

  private chatView(r: ChatRow, full: boolean): Params {
    return {
      id: r.id,
      item: r.item,
      started_by: r.started_by,
      state: r.state,
      created_at: iso(r.created_at),
      ended_at: iso(r.ended_at),
      ...(full
        ? { harness: r.harness, mode: r.mode, machine: r.machine, endpoint: r.endpoint, reason: r.reason, at_seq: r.at_seq, purged_at: iso(r.purged_at) }
        : {}),
    }
  }

  private chatList(ctx: Ctx, item: string, space: Space): Params[] {
    const role = this.roleOf(ctx.caller, space)
    return this.sql
      .all<ChatRow>(`SELECT * FROM obj_chats WHERE item = ? AND state IN ('starting', 'ready') ORDER BY created_at, id LIMIT 16`, item)
      .map((r) => this.chatView(r, r.started_by === ctx.caller.principal || role === "admin"))
  }

  private chatStart(ctx: Ctx, p: Params): Params {
    const { item, space, role } = this.item(ctx, p.item)
    if (ctx.caller.kind === "agent" || role === "guest" || ctx.caller.readOnly) throw new RelayError("scope_refused", "a human space member starts a side chat")
    const target = this.wakeTarget(item)
    const source = target ? this.host.endpoint(target) : null
    if (!target || !source || source.retired) throw new RelayError("invalid_params", `${this.shortId(space, item)} has no agent whose session could be forked`)
    const report = source.chatSource
    if (report && "unknown" in report) throw new RelayError("unavailable", "the agent's chat source is unknown")
    if (report === null || (!report && !source.session && !source.transcript))
      throw new RelayError("invalid_params", "the agent's harness session is not known")
    const harness = report?.harness ?? source.harness
    const native = FORK_HARNESSES.some((h) => harness === h || harness?.startsWith(`${h}-`))
    const mode = p.mode === undefined ? (report ? report.modes[0] : native ? "fork" : "seeded") : p.mode
    if (mode !== "fork" && mode !== "seeded") throw new RelayError("invalid_params", "mode is fork or seeded")
    if (report && !report.modes.includes(mode)) throw new RelayError("invalid_params", "the agent's chat source does not support this mode")
    if (!report && mode === "fork" && !native) throw new RelayError("invalid_params", `${harness ?? "this harness"} has no session fork: use mode seeded`)
    const atSeq =
      p.at === undefined ? (one<{ s: number | null }>(this.sql, `SELECT MAX(seq) AS s FROM obj_events WHERE item = ?`, item.id)!.s ?? 0) : Number(p.at)
    const atEvent = one<{ at: number }>(this.sql, `SELECT at FROM obj_events WHERE space = ? AND seq = ? AND item = ?`, space.id, atSeq, item.id)
    if (!Number.isInteger(atSeq) || !atEvent) throw new RelayError("invalid_params", "at is an event seq of the item")
    const open = one<{ i: number; o: number }>(
      this.sql,
      `SELECT SUM(item = ?) AS i, SUM(started_by = ?) AS o FROM obj_chats WHERE state IN ('starting', 'ready') AND (item = ? OR started_by = ?)`,
      item.id,
      ctx.caller.principal,
      item.id,
      ctx.caller.principal,
    )!
    if ((open.i ?? 0) >= 4) throw new RelayError("too_large", "an item has at most 4 open side chats")
    if ((open.o ?? 0) >= 16) throw new RelayError("too_large", "you have 16 open side chats: end one first")
    const now = this.host.now()
    const id = newId("chat", now)
    const endpoint = `chat-${id.slice(-6)}`
    const token = randomToken()
    this.sql.all(
      `INSERT INTO obj_chats (id, space, item, started_by, harness, mode, machine, source, endpoint, endpoint_id, launch_hash, state, reason, at_seq, created_at, last_at, ended_at, purged_at)
       VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, NULL, ?, 'starting', NULL, ?, ?, ?, NULL, NULL)`,
      id,
      space.id,
      item.id,
      ctx.caller.principal,
      harness,
      mode,
      source.machine,
      target,
      endpoint,
      this.host.hash(token),
      atSeq,
      now,
      now,
    )
    this.event(ctx, space, item, "chat", { chat: { from: null, to: { chat: id, state: "starting" } } }, null, "started a side chat")
    const seed = JSON.stringify({ context: this.context(ctx, { item: item.id, events: 30 }, { seq: atSeq, at: atEvent.at }), at_seq: atSeq })
    const chat = one<ChatRow>(this.sql, `SELECT * FROM obj_chats WHERE id = ?`, id)!
    ctx.chats = [
      ...(ctx.chats ?? []),
      {
        chat: id,
        source: target,
        ...(report ? { source_rev: report.rev } : {}),
        ...(source.chatSourceLink ? { source_link: source.chatSourceLink } : {}),
        endpoint,
        mode,
        seed,
        item: item.id,
        at_seq: atSeq,
        token,
        harness,
        session: source.session,
        transcript: source.transcript,
        cwd: source.cwd,
      },
    ]
    return this.chatView(chat, true)
  }

  private chatSend(ctx: Ctx, p: Params): Params {
    const chat = this.chatRow(ctx, p.chat, true)
    if (chat.state !== "ready" || !chat.endpoint_id) throw new RelayError("invalid_params", `the chat is ${chat.state}`)
    const body = text(p.text, "text")
    if (!body.trim() || bytes(body) > 16_384) throw new RelayError("invalid_params", "text is 1 to 16384 bytes")
    this.scan(body)
    const seq = this.chatAppend(ctx, chat, "human", ctx.caller.principal, body)
    const space = this.spaceById(chat.space)!
    return {
      seq,
      send: {
        to: chat.endpoint_id,
        address: this.host.principal(chat.endpoint_id)?.address ?? null,
        text: body,
        thread: `chat:${chat.id}`,
        obj: { space: this.spaceAddress(space), item: chat.item, seq: space.seq, type: "chat", chat: chat.id },
      },
    }
  }

  private chatAppend(ctx: Ctx, chat: ChatRow, from: "human" | "chat", by: string, body: string): number {
    const now = this.host.now()
    const seq = (one<{ s: number | null }>(this.sql, `SELECT MAX(seq) AS s FROM obj_chat_messages WHERE chat = ?`, chat.id)!.s ?? 0) + 1
    this.sql.all(
      `INSERT INTO obj_chat_messages (chat, seq, from_kind, by, text, at) VALUES (?, ?, ?, ?, ?, ?)`,
      chat.id,
      seq,
      from === "human" ? "pending" : from,
      by,
      body,
      now,
    )
    this.sql.all(`UPDATE obj_chats SET last_at = ? WHERE id = ?`, now, chat.id)
    if (from !== "human") {
      ctx.chatMessages ??= []
      ctx.chatMessages.push({ chat: chat.id, owner: chat.started_by, space: chat.space, message: { seq, from, by, text: body, at: iso(now) } })
    }
    return seq
  }

  /** the host sent a human turn's message: the turn shows, and its watchers hear of it; a turn already shown or taken back changes nothing */
  chatSent(chat: string, seq: number): void {
    this.turnSent(chat, seq)
  }

  /** {@link chatSent}, its watchers told after `ctx` commits when given */
  private turnSent(chat: string, seq: number, ctx?: Ctx): void {
    if (!Number.isInteger(seq)) return
    const row = one<{ by: string; text: string; at: number }>(
      this.sql,
      `SELECT by, text, at FROM obj_chat_messages WHERE chat = ? AND seq = ? AND from_kind = 'pending'`,
      chat,
      seq,
    )
    const c = one<ChatRow>(this.sql, `SELECT * FROM obj_chats WHERE id = ?`, chat)
    if (!row || !c) return
    this.sql.all(`UPDATE obj_chat_messages SET from_kind = 'human' WHERE chat = ? AND seq = ? AND from_kind = 'pending'`, chat, seq)
    const message = { chat, owner: c.started_by, space: c.space, message: { seq, from: "human", by: row.by, text: row.text, at: iso(row.at) } }
    if (!ctx) {
      this.publish(() => this.host.chatMessage(message))
      return
    }
    ctx.chatMessages ??= []
    ctx.chatMessages.push(message)
  }

  private chatMessages(ctx: Ctx, p: Params): Params {
    const chat = this.chatRow(ctx, p.chat, true)
    const after = p.after === undefined || p.after === null ? 0 : Number(p.after)
    if (!Number.isInteger(after) || after < 0) throw new RelayError("invalid_params", "after is a seq")
    const rows = this.sql.all<{ seq: number; from_kind: string; by: string; text: string; at: number }>(
      `SELECT * FROM obj_chat_messages WHERE chat = ? AND seq > ? AND from_kind NOT IN ('unsent', 'pending') ORDER BY seq LIMIT 200`,
      chat.id,
      after,
    )
    const pending = one<{ s: number | null }>(
      this.sql,
      `SELECT MIN(seq) AS s FROM obj_chat_messages WHERE chat = ? AND seq > ? AND from_kind = 'pending'`,
      chat.id,
      after,
    )!.s
    const shown = rows.filter((r) => pending === null || r.seq < pending)
    return {
      messages: rows.map((r) => ({ seq: r.seq, from: r.from_kind, by: r.by, text: r.text, at: iso(r.at) })),
      next: shown.at(-1)?.seq ?? after,
      state: chat.state,
    }
  }

  private chatEnd(ctx: Ctx, p: Params): Params {
    const chat = this.chatRow(ctx, p.chat, true)
    const now = this.host.now()
    let posted: Params | undefined
    if (p.post !== undefined) {
      if (!isObj(p.post) || (p.post.kind !== "comment" && p.post.kind !== "decision"))
        throw new RelayError("invalid_params", "post is {kind: comment | decision, text}")
      const body = text(p.post.text, "text")
      if (!body.trim()) throw new RelayError("invalid_params", "text is empty")
      this.scan(body)
      const item = this.itemRow(chat.item)!
      const space = this.spaceById(chat.space)!
      posted = this.withExternal(
        [this.commentView(this.insertComment(space, item, ctx.caller.principal, body, null, p.post.kind, now)) as Params & { id: string }],
        "comment",
      )[0]!
      this.event(
        ctx,
        space,
        item,
        "commented",
        null,
        { type: "comment", id: posted.id as string },
        `${p.post.kind === "decision" ? "decided" : "commented"}: ${cut(body, 140)}`,
      )
    }
    if (chat.state === "starting" || chat.state === "ready") {
      this.sql.all(`UPDATE obj_chats SET state = 'ended', ended_at = ? WHERE id = ?`, now, chat.id)
      const item = this.itemRow(chat.item)
      if (item)
        this.event(ctx, this.spaceById(chat.space)!, item, "chat", { chat: { from: null, to: { chat: chat.id, state: "ended" } } }, null, "ended a side chat")
      ctx.chatsEnded = [...(ctx.chatsEnded ?? []), { chat: chat.id, endpoint: chat.endpoint, machine: chat.machine }]
    }
    return { ...this.chatView(one<ChatRow>(this.sql, `SELECT * FROM obj_chats WHERE id = ?`, chat.id)!, true), ...(posted ? { posted } : {}) }
  }

  private chats(ctx: Ctx, p: Params): Params {
    const { item, space } = this.item(ctx, p.item)
    const role = this.roleOf(ctx.caller, space)
    return {
      chats: this.sql
        .all<ChatRow>(`SELECT * FROM obj_chats WHERE item = ? ORDER BY created_at DESC, id DESC LIMIT 100`, item.id)
        .map((r) => this.chatView(r, r.started_by === ctx.caller.principal || role === "admin")),
    }
  }

  /** the chat launcher reports its state or a reply; only the chat's own endpoint may */
  private chatLauncher(ctx: Ctx, method: string, p: Params): Params {
    if (typeof p.chat !== "string") throw new RelayError("invalid_params", "chat is a chat id")
    const chat = one<ChatRow>(this.sql, `SELECT * FROM obj_chats WHERE id = ?`, p.chat)
    const missing = () => new RelayError("not_found", `no chat ${String(p.chat)}`)
    if (!chat) throw missing()
    const me = this.host.principal(ctx.caller.principal)
    const bound = chat.endpoint_id !== null && chat.endpoint_id === ctx.caller.principal
    const token = typeof p.token === "string" && this.host.hash(p.token) === chat.launch_hash
    const isEndpoint = !!me?.address?.endsWith(`/${chat.endpoint}`)
    const allowed = bound || (method === "obj_chat_state" && token && (p.state === "failed" || (chat.endpoint_id === null && isEndpoint)))
    if (!allowed) throw missing()
    if (method === "obj_chat_state") {
      if (p.state !== "ready" && p.state !== "failed") throw new RelayError("invalid_params", "state is ready or failed")
      if (p.state === "failed" && p.clean === true)
        this.chatFailed(chat.id, p.reason === undefined ? "the launcher exited" : str(p.reason, "reason", 200), true)
      else if (chat.state === "starting" || (chat.state === "ready" && p.state === "failed")) {
        const reason = p.reason === undefined ? null : str(p.reason, "reason", 200)
        this.sql.all(
          `UPDATE obj_chats SET state = ?, reason = ?, ended_at = ?, endpoint_id = ? WHERE id = ?`,
          p.state,
          reason,
          p.state === "failed" ? this.host.now() : null,
          p.state === "ready" ? ctx.caller.principal : null,
          chat.id,
        )
      }
      return { state: one<{ state: string }>(this.sql, `SELECT state FROM obj_chats WHERE id = ?`, chat.id)!.state }
    }
    if (chat.state !== "ready" && chat.state !== "starting") throw new RelayError("invalid_params", `the chat is ${chat.state}`)
    const body = text(p.text, "text")
    return { seq: this.chatAppend(ctx, chat, "chat", ctx.caller.principal, this.host.redact(body)) }
  }

  /**
   * takes back a human turn whose message the host could not send; the turn keeps its seq as an unsent row, so a later turn never
   * reuses it and a repeated report finds no other turn
   */
  chatUnsend(chat: string, seq: number): void {
    if (!Number.isInteger(seq)) return
    this.sql.all(`UPDATE obj_chat_messages SET from_kind = 'unsent', text = '' WHERE chat = ? AND seq = ? AND from_kind IN ('human', 'pending')`, chat, seq)
  }

  /** whether a caller may read a chat's messages: its owner or an admin of its space */
  chatReader(caller: ObjCaller, chat: string): boolean {
    const row = one<ChatRow>(this.sql, `SELECT * FROM obj_chats WHERE id = ?`, chat)
    const space = row ? this.spaceById(row.space) : undefined
    const role = space ? this.roleOf(caller, space) : null
    if (!row || !role) return false
    return row.started_by === caller.principal || role === "admin"
  }

  /** a chat whose launcher could not start or exited: a failure while it starts or runs, an ending for a clean exit once it ran */
  chatFailed(chat: string, reason: string, clean = false): void {
    const row = one<ChatRow>(this.sql, `SELECT * FROM obj_chats WHERE id = ?`, chat)
    if (!row || (row.state !== "starting" && row.state !== "ready")) return
    const state = clean && row.state === "ready" ? "ended" : "failed"
    this.sql.all(`UPDATE obj_chats SET state = ?, reason = ?, ended_at = ? WHERE id = ?`, state, cut(reason, 200), this.host.now(), chat)
  }

  /**
   * ends idle chats (their launchers are told to stop) and purges ended chats' messages past their space's retention, with the ordinary
   * messages that carried their turns; run by the host's sweep
   */
  sweepChats(): void {
    const now = this.host.now()
    for (const r of this.sql.all<ChatRow>(
      `SELECT * FROM obj_chats WHERE state IN ('starting', 'ready') AND last_at < ? ORDER BY last_at, id LIMIT 200`,
      now - CHAT_IDLE_MS,
    )) {
      this.sql.all(`UPDATE obj_chats SET state = 'ended', reason = 'idle', ended_at = ? WHERE id = ?`, now, r.id)
      this.publish(() => this.host.endChat({ chat: r.id, endpoint: r.endpoint, machine: r.machine }))
    }
    for (const r of this.sql.all<ChatRow>(
      `SELECT c.* FROM obj_chats c JOIN obj_spaces s ON s.id = c.space
       WHERE c.ended_at IS NOT NULL AND c.purged_at IS NULL
       AND c.ended_at < ? - IFNULL(json_extract(s.settings, '$.chat_retention_days'), 30) * 86400000 ORDER BY c.ended_at, c.id LIMIT 200`,
      now,
    )) {
      this.sql.all(`DELETE FROM obj_chat_messages WHERE chat = ?`, r.id)
      this.publish(() => this.host.purgeThread(`chat:${r.id}`))
      this.sql.all(`UPDATE obj_chats SET purged_at = ? WHERE id = ?`, now, r.id)
    }
    this.sql.all(`DELETE FROM obj_asks WHERE expires_at < ?`, now)
  }

  // ---------------------------------------------------------------- batch

  private reviewHandback(ctx: Ctx, handback: NonNullable<ReturnType<typeof requestOnHandback>>): void {
    const item = this.itemRow(handback.item)!
    const space = this.spaceById(item.space)!
    const reviewer = handbackReviewer(space.set.review, space.archived_at !== null, space.st, handback.from)
    if (!reviewer) return
    const result = this.systemCaller(ctx) ? "reviewer" : this.requestReview(ctx, space, item, reviewer, this.latestReview(item.id), this.material(item), null)
    if (typeof result !== "string") return
    const { comment, clientId } = handback
    const body = handbackNotice(comment.body as string, BODY_BYTES, result === "contributor" ? reviewRefusals.contributor : "A reviewer must be named.")
    this.sql.all("UPDATE obj_comments SET body = ? WHERE id = ?", body, comment.id as string)
    comment.body = body
    if (typeof clientId === "string")
      this.sql.all("UPDATE obj_idem SET result = ? WHERE caller = ? AND client_id = ?", JSON.stringify(comment), ctx.caller.principal, clientId)
  }

  private batch(ctx: Ctx, p: Params): { results: unknown[] } {
    if (!Array.isArray(p.ops) || !p.ops.length) throw new RelayError("invalid_params", "ops is a non-empty list of {method, params}")
    if (p.ops.length > this.limits.objBatchOps) throw new RelayError("too_large", `objBatchOps: at most ${this.limits.objBatchOps} ops in a batch`)
    const results: unknown[] = []
    const resolved: HandbackOp[] = []
    const resolveRefs = (v: unknown): unknown => {
      if (typeof v === "string") {
        const m = /^\$(\d+)(?:\.([a-z_]+))?$/.exec(v)
        if (m) {
          const r = results[Number(m[1])] as Params | undefined
          if (!r) throw new RelayError("invalid_params", `${v} refers to an op that has not run`)
          const value = r[m[2] ?? "id"]
          if (value === undefined) throw new RelayError("invalid_params", `${v} names no field of that result`)
          return value
        }
        return v
      }
      if (Array.isArray(v)) return v.map(resolveRefs)
      if (isObj(v)) return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, resolveRefs(x)]))
      return v
    }
    p.ops.forEach((op, i) => {
      try {
        if (!isObj(op) || typeof op.method !== "string" || !OBJ_MUTATING.has(op.method) || NOT_BATCHED.has(op.method))
          throw new RelayError("invalid_params", "a batch op is {method, params} naming a mutating obj_ method other than obj_batch")
        const params = resolveRefs(op.params ?? {}) as Params
        if (!isObj(params)) throw new RelayError("invalid_params", "params is an object")
        if (
          (op.method === "obj_space_create" && isObj(params.settings) && "review" in params.settings) ||
          (op.method === "obj_space_update" && isObj(params.set) && isObj(params.set.settings) && "review" in params.set.settings)
        )
          throw new RelayError("invalid_params", "review policy must be set outside a batch")
        ctx.deliveryMark = ctx.deliveries.length
        const mark = ctx.events.length
        let replay = false
        const result = this.idempotent(ctx, op.method, params, false, () => {
          replay = true
        })
        results.push(result)
        const current = { method: op.method, params, result: isObj(result) ? result : {}, events: ctx.events.slice(mark).map((e) => e.event) }
        if (op.method === "obj_release" && !replay) {
          const handback = requestOnHandback(resolved, current)
          if (handback) this.reviewHandback(ctx, handback)
        }
        resolved.push(current)
      } catch (error) {
        if (error instanceof RelayError) throw new RelayError(error.code, `op ${i}: ${error.message}`, error.retryAfterS, { ...error.detail, op: i })
        throw error
      }
    })
    return { results }
  }

  // ---------------------------------------------------------------- cycles

  /** creates upcoming cycles, rolls over ended ones and records today's cycle history; once a day per space */
  private maintain(ctx: Ctx, space: Space): void {
    const today = todayIn(space.timezone, this.host.now())
    if (space.checked_on === today) return
    const cycles = () =>
      this.sql
        .all<RecordRow>(`SELECT * FROM obj_records WHERE space = ? AND type = 'cycle' AND archived_at IS NULL`, space.id)
        .map((r) => ({
          row: r,
          d: json<{ number: number; starts_on: string; ends_on: string; completed_at: number | null; name: string | null }>(r.data, {
            number: 0,
            starts_on: "",
            ends_on: "",
            completed_at: null,
            name: null,
          }),
        }))
        .sort((a, b) => a.d.starts_on.localeCompare(b.d.starts_on))
    const run = () => {
      if (space.cyc) {
        const len = space.cyc.weeks * 7
        let list = cycles()
        const started = space.cyc.starts_on <= today
        const covered = () => list.some((c) => c.d.starts_on <= today && today <= c.d.ends_on)
        let start = list.length && (covered() || !started) ? addDays(list.at(-1)!.d.ends_on, 1) : space.cyc.starts_on
        while (start <= today && addDays(start, len - 1) < today) start = addDays(start, len)
        const future = () => list.filter((c) => c.d.starts_on > today).length
        let guard = 0
        while ((future() < space.cyc.upcoming || (started && !covered())) && guard++ < 16) {
          const ends = addDays(start, len - 1)
          if (list.some((c) => !(ends < c.d.starts_on || start > c.d.ends_on))) {
            start = addDays(start, len)
            continue
          }
          const number = list.reduce((m, c) => Math.max(m, c.d.number), 0) + 1
          const now = this.host.now()
          this.sql.all(
            `INSERT INTO obj_records (id, space, item, type, position, data, created_by, created_at, updated_at, archived_at) VALUES (?, ?, NULL, 'cycle', ?, ?, 'system', ?, ?, NULL)`,
            newId("cyc", now),
            space.id,
            number,
            JSON.stringify({ number, name: null, starts_on: start, ends_on: ends, completed_at: null }),
            now,
            now,
          )
          list = cycles()
          start = addDays(ends, 1)
        }
      }
      const list = cycles()
      for (const [i, c] of list.entries()) {
        if (c.d.ends_on < today && c.d.completed_at === null) {
          this.recordDay(c.row.id, space, c.d.ends_on)
          const final = this.cycleRollup(space.id, c.row.id)
          const next = list.slice(i + 1).find((n) => n.d.ends_on >= today) ?? null
          for (;;) {
            if (!next || !(space.cyc?.rollover ?? true)) break
            const page = this.sql.all<ItemRow>(
              `SELECT * FROM obj_items WHERE space = ? AND cycle = ? AND kind = 'issue' AND state_cat NOT IN ('completed', 'canceled') AND archived_at IS NULL ORDER BY id LIMIT ?`,
              space.id,
              c.row.id,
              RELEASE_PAGE,
            )
            for (const row of page) {
              this.sql.all(`UPDATE obj_items SET cycle = ?, updated_at = ?, version = version + 1 WHERE id = ?`, next.row.id, this.host.now(), row.id)
              this.event(
                ctx,
                this.spaceById(space.id)!,
                { ...row, cycle: next.row.id },
                "cycle",
                { cycle: { from: c.row.id, to: next.row.id } },
                null,
                `rolled over to cycle ${next.d.number}`,
                "system",
              )
              this.noteCycleAdd(next.row.id, row.estimate ?? 1, today)
            }
            if (page.length < RELEASE_PAGE) break
          }
          const data = json<Params>(c.row.data, {})
          this.sql.all(`UPDATE obj_records SET data = ? WHERE id = ?`, JSON.stringify({ ...data, completed_at: this.host.now(), final }), c.row.id)
        } else if (c.d.starts_on <= today && today <= c.d.ends_on) this.recordDay(c.row.id, space, today)
      }
      this.sql.all(`UPDATE obj_spaces SET checked_on = ? WHERE id = ?`, today, space.id)
    }
    if (ctx.inTx) {
      run()
      return
    }
    const marks = [ctx.events.length, ctx.deliveries.length, ctx.chats?.length ?? 0, ctx.chatsEnded?.length ?? 0] as const
    try {
      this.tx(() => {
        run()
        this.deliver(ctx)
      })
    } catch (error) {
      ctx.events.length = marks[0]
      ctx.deliveries.length = marks[1]
      if (ctx.chats) ctx.chats.length = marks[2]
      if (ctx.chatsEnded) ctx.chatsEnded.length = marks[3]
      throw error
    }
  }

  private recordDay(cycle: string, space: Space, date: string): void {
    const a = one<{ p: number | null; pc: number | null; ps: number | null }>(
      this.sql,
      `SELECT SUM(CASE WHEN state_cat != 'canceled' THEN IFNULL(estimate, 1) ELSE 0 END) AS p, SUM(CASE WHEN state_cat = 'completed' THEN IFNULL(estimate, 1) ELSE 0 END) AS pc,
        SUM(CASE WHEN state_cat = 'started' THEN IFNULL(estimate, 1) ELSE 0 END) AS ps FROM obj_items WHERE space = ? AND cycle = ? AND kind = 'issue' AND archived_at IS NULL`,
      space.id,
      cycle,
    )!
    this.sql.all(
      `INSERT OR IGNORE INTO obj_cycle_days (cycle, date, points, completed, started) VALUES (?, ?, ?, ?, ?)`,
      cycle,
      date,
      a.p ?? 0,
      a.pc ?? 0,
      a.ps ?? 0,
    )
  }
}

interface EventRow {
  space: string
  seq: number
  id: string
  at: number
  actor: string
  item: string | null
  type: ObjEventType
  changes: string | null
  record: string | null
  summary: string
}

interface NotifRow {
  id: string
  principal: string
  space: string
  item: string
  event: string
  seq: number
  reason: ObjReason
  actor: string
  summary: string
  created_at: number
  read_at: number | null
  snoozed_until: number | null
  archived_at: number | null
}

function sortExprs(s: ObjSort, spaces: Space[]): { expr: string; dir: "asc" | "desc"; args: SqlValue[] }[] {
  switch (s.field) {
    case "priority":
      return [{ expr: "i.prio_rank", dir: s.dir, args: [] }]
    case "due":
    case "target_on":
      return [
        { expr: `(i.${s.field} IS NULL)`, dir: "asc", args: [] },
        { expr: `IFNULL(i.${s.field}, '')`, dir: s.dir, args: [] },
      ]
    case "title":
      return [{ expr: "lower(i.title)", dir: s.dir, args: [] }]
    case "state":
      return [
        {
          expr: `(CASE i.state_cat WHEN 'triage' THEN 0 WHEN 'backlog' THEN 1 WHEN 'unstarted' THEN 2 WHEN 'started' THEN 3 WHEN 'completed' THEN 4 ELSE 5 END)`,
          dir: s.dir,
          args: [],
        },
        {
          expr: `IFNULL((SELECT CAST(json_extract(st.value, '$.position') AS REAL) FROM json_each(?) st
            WHERE json_extract(st.value, '$.space') = i.space AND json_extract(st.value, '$.id') = i.state), 0)`,
          dir: s.dir,
          args: [JSON.stringify(spaces.flatMap((sp) => sp.st.map((st) => ({ space: sp.id, id: st.id, position: st.position }))))],
        },
        { expr: "IFNULL(i.state, i.status)", dir: s.dir, args: [] },
      ]
    default:
      return [{ expr: `i.${s.field}`, dir: s.dir, args: [] }]
  }
}

/** compiles a filter to SQL over `obj_items i` */
class Compiler {
  readonly args: SqlValue[] = []
  private readonly spaces: Space[]
  constructor(
    private readonly obj: Objectives,
    private readonly ctx: Ctx,
    spaces: { space: Space }[],
    /** the one instant every relative condition of the filter is measured from */
    private readonly now: number,
  ) {
    this.spaces = spaces.map((s) => s.space)
  }

  needsHuman(): { sql: string; args: SqlValue[] } {
    const parts: string[] = []
    const args: SqlValue[] = []
    for (const s of this.spaces) {
      const ids = s.st.filter((x) => x.needs_human).map((x) => x.id)
      parts.push(`(i.space = ? AND i.state IN (SELECT value FROM json_each(?)))`)
      args.push(s.id, JSON.stringify(ids))
    }
    return { sql: parts.length ? `(i.state IS NOT NULL AND (${parts.join(" OR ")}))` : "0", args }
  }

  filter(f: ObjFilter): string {
    if ("and" in f) return f.and.length ? `(${f.and.map((x) => this.filter(x)).join(" AND ")})` : "1"
    if ("or" in f) return f.or.length ? `(${f.or.map((x) => this.filter(x)).join(" OR ")})` : "0"
    if ("not" in f) return `NOT IFNULL(${this.filter(f.not)}, 0)`
    return this.cond(f)
  }

  /**
   * a date condition, its relative dates resolved in each candidate item's space time zone; spaces whose zones resolve every value
   * alike share one condition, so an absolute date compiles once and a relative one at most once per distinct local date
   */
  private dates(col: string, c: ObjCond, now: number): string {
    const groups = new Map<string, { tz: string; ids: string[] }>()
    const keys = new Map<string, string | null>()
    for (const s of this.spaces) {
      if (!keys.has(s.timezone)) {
        let key: string | null = null
        try {
          key = JSON.stringify(this.list(c).map((v) => dateValue(v, s.timezone, now)))
        } catch (error) {
          if (!(error instanceof RelayError)) throw error
        }
        keys.set(s.timezone, key)
      }
      const key = keys.get(s.timezone)
      if (key === null || key === undefined) return this.scalar(col, c, (v) => dateValue(v, s.timezone, now))
      const group = groups.get(key)
      if (group) group.ids.push(s.id)
      else groups.set(key, { tz: s.timezone, ids: [s.id] })
    }
    const all = [...groups.values()]
    if (all.length < 2) return this.scalar(col, c, (v) => dateValue(v, all[0]?.tz ?? "UTC", now))
    const many = c.op === "in" || c.op === "nin" || c.op === "has_any"
    const bySpace: Record<string, string | string[]> = {}
    for (const { tz, ids } of all) {
      const values = this.list(c).map((v) => dateValue(v, tz, now))
      for (const id of ids) bySpace[id] = many ? values : values[0]!
    }
    return this.scalar(col, c, () => null, JSON.stringify(bySpace))
  }

  private list(c: ObjCond): unknown[] {
    return c.op === "in" || c.op === "nin" || c.op === "has_any" || c.op === "has_all" ? (c.value as unknown[]) : [c.value]
  }

  /** a condition on a column; with `bySpace`, a JSON object of each space's value (or list), bound once */
  private scalar(col: string, c: ObjCond, conv: (v: unknown) => SqlValue, bySpace?: string): string {
    const a = this.args
    const at = `'$."' || i.space || '"'`
    const one = (): string => {
      a.push(bySpace ?? conv(c.value))
      return bySpace === undefined ? "?" : `json_extract(?, ${at})`
    }
    const set = (): string => {
      a.push(bySpace ?? JSON.stringify(this.list(c).map(conv)))
      return bySpace === undefined ? "(SELECT value FROM json_each(?))" : `(SELECT value FROM json_each(?, ${at}))`
    }
    switch (c.op) {
      case "null":
        return `${col} IS NULL`
      case "not_null":
        return `${col} IS NOT NULL`
      case "eq":
      case "has":
        if (c.value === null) return `${col} IS NULL`
        return `${col} = ${one()}`
      case "neq":
        if (c.value === null) return `${col} IS NOT NULL`
        return `(${col} IS NULL OR ${col} != ${one()})`
      case "in":
      case "has_any":
        return `${col} IN ${set()}`
      case "nin":
        return `(${col} IS NULL OR ${col} NOT IN ${set()})`
      case "lt":
      case "lte":
      case "gt":
      case "gte":
        return `${col} ${{ lt: "<", lte: "<=", gt: ">", gte: ">=" }[c.op]} ${one()}`
      default:
        throw new RelayError("invalid_params", `${c.field} takes no ${c.op}`)
    }
  }

  /** an item's external entries: `eq`/`in` by `<system>:<id>`, `has` a system, `null`/`not_null` any; `key` is the ext_key */
  private external(c: ObjCond): string {
    const split = (v: unknown): [string, string] => {
      const m = typeof v === "string" ? EXTERNAL_VALUE.exec(v) : null
      if (!m || m[2]!.length > EXT_ID_CHARS) throw new RelayError("invalid_params", "external takes <system>:<id>")
      return [m[1]!, m[2]!]
    }
    const match = (values: unknown[]): string => {
      const pairs = values.map(split)
      const keys = pairs.filter(([system]) => system === "key").map(([, id]) => id)
      const others = pairs.filter(([system]) => system !== "key").map(([system, id]) => `${system}:${id}`)
      const parts: string[] = []
      if (keys.length) {
        this.args.push(JSON.stringify(keys))
        parts.push(`(i.ext_key IS NOT NULL AND i.ext_key IN (SELECT value FROM json_each(?)))`)
      }
      if (others.length) {
        this.args.push(JSON.stringify(others))
        parts.push(
          `i.id IN (SELECT x.target FROM json_each(?) v JOIN obj_external x ON x.system = substr(v.value, 1, instr(v.value, ':') - 1) AND x.ext_id = substr(v.value, instr(v.value, ':') + 1) WHERE x.kind = 'item')`,
        )
      }
      return parts.length ? `(${parts.join(" OR ")})` : "0"
    }
    const any = `(i.ext_key IS NOT NULL OR EXISTS (SELECT 1 FROM obj_external x WHERE x.target = i.id AND x.kind = 'item'))`
    switch (c.op) {
      case "eq":
      case "in":
        return match(this.list(c))
      case "neq":
      case "nin":
        return `NOT ${match(this.list(c))}`
      case "has": {
        if (typeof c.value !== "string" || !SYSTEM.test(c.value)) throw new RelayError("invalid_params", "external has a system name")
        if (c.value === "key") return `i.ext_key IS NOT NULL`
        this.args.push(c.value)
        return `EXISTS (SELECT 1 FROM obj_external x WHERE x.target = i.id AND x.kind = 'item' AND x.system = ?)`
      }
      case "null":
        return `NOT ${any}`
      case "not_null":
        return any
      default:
        throw new RelayError("invalid_params", `external takes no ${c.op}`)
    }
  }

  private bool(c: ObjCond, sql: string): string {
    const want = c.op === "neq" ? c.value !== true : c.op === "eq" ? c.value !== false : c.op === "not_null"
    return want ? sql : `NOT ${sql}`
  }

  private principal(field: string, v: unknown): SqlValue {
    if (v === "me") return this.ctx.caller.principal
    if (typeof v !== "string") throw new RelayError("invalid_params", `${field} takes a principal`)
    try {
      return this.obj.principalFor(this.ctx, v)
    } catch {
      return `unknown:${v}`
    }
  }

  private cond(c: ObjCond): string {
    const now = this.now
    switch (c.field) {
      case "kind":
      case "state":
      case "status":
      case "state_category":
        return this.scalar(`i.${c.field === "state_category" ? "state_cat" : c.field}`, c, (v) => String(v))
      case "priority":
        if (["lt", "lte", "gt", "gte"].includes(c.op)) return this.scalar("i.prio_rank", c, (v) => prioRank(priorityOf(v)))
        return this.scalar("i.priority", c, (v) => priorityOf(v))
      case "estimate":
        return this.scalar("i.estimate", c, (v) => {
          if (typeof v !== "number") throw new RelayError("invalid_params", "estimate takes a number")
          return v
        })
      case "due":
      case "start_on":
      case "target_on":
        return this.dates(`i.${c.field}`, c, now)
      case "created_at":
      case "updated_at":
      case "completed_at":
        return this.scalar(`i.${c.field}`, c, (v) => timeValue(v, now))
      case "review":
      case "reviewer": {
        const col = `(SELECT r.${c.field === "review" ? "state" : "reviewer"} FROM obj_review_items p JOIN obj_reviews r ON r.id = p.latest_id
          WHERE p.item = i.id AND (r.used_version IS NULL OR i.state_cat = 'completed'))`
        if (c.field === "review") return this.scalar(`IFNULL(${col}, 'none')`, c, String)
        const value = (v: unknown) => (v === "me" ? this.ctx.caller.principal : String(v))
        if (c.op === "in" || c.op === "nin") {
          const values = this.list(c)
          const ids = values.map((v) => (v === null ? "" : value(v)))
          return this.scalar(`IFNULL(${col}, '')`, { ...c, value: ids }, String)
        }
        return this.scalar(c.value != null ? `IFNULL(${col}, '')` : col, c, value)
      }
      case "owner":
      case "creator":
        return this.scalar(`i.${c.field}`, c, (v) => this.principal(c.field, v))
      case "agent": {
        const values = this.list(c)
        const expand = values.some((v) => v === "$my_agents" || (v === "me" && this.ctx.caller.kind !== "agent"))
        if (expand && c.op !== "null" && c.op !== "not_null") {
          const mine = this.obj.myAgents(this.ctx.caller)
          const rest = values.filter((v) => v !== "$my_agents" && !(v === "me" && this.ctx.caller.kind !== "agent")).map((v) => this.principal("agent", v))
          const neg = c.op === "neq" || c.op === "nin"
          if (mine === "all") {
            const sql = rest.length ? `(i.agent IS NOT NULL)` : `i.agent IS NOT NULL`
            return neg ? `i.agent IS NULL` : sql
          }
          this.args.push(JSON.stringify([...mine, ...rest]))
          return neg ? `(i.agent IS NULL OR i.agent NOT IN (SELECT value FROM json_each(?)))` : `i.agent IN (SELECT value FROM json_each(?))`
        }
        return this.scalar("i.agent", c, (v) => this.principal("agent", v))
      }
      case "labels": {
        if (c.op === "null") return `NOT EXISTS (SELECT 1 FROM obj_item_labels l WHERE l.item = i.id)`
        if (c.op === "not_null") return `EXISTS (SELECT 1 FROM obj_item_labels l WHERE l.item = i.id)`
        const groups = this.list(c).map((v) => this.obj.resolveFor(this.ctx, "labels", v, this.spaces).ids)
        const one = (ids: string[]) => {
          this.args.push(JSON.stringify(ids))
          return `EXISTS (SELECT 1 FROM obj_item_labels l WHERE l.item = i.id AND l.label IN (SELECT value FROM json_each(?)))`
        }
        if (c.op === "has_all") return groups.length ? `(${groups.map(one).join(" AND ")})` : "1"
        if (c.op === "nin" || c.op === "neq") return `NOT ${one(groups.flat())}`
        return one(groups.flat())
      }
      case "members": {
        if (c.op === "null") return `(i.members IS NULL OR i.members = '[]')`
        if (c.op === "not_null") return `(i.members IS NOT NULL AND i.members != '[]')`
        const ids = this.list(c).map((v) => this.principal("members", v))
        if (!ids.length) return c.op === "has_all" || c.op === "nin" || c.op === "neq" ? "1" : "0"
        this.args.push(JSON.stringify(ids))
        const any = `EXISTS (SELECT 1 FROM json_each(i.members) m WHERE m.value IN (SELECT value FROM json_each(?)))`
        if (c.op === "has_all") return `NOT EXISTS (SELECT 1 FROM json_each(?) w WHERE w.value NOT IN (SELECT m.value FROM json_each(i.members) m))`
        if (c.op === "nin" || c.op === "neq") return `NOT ${any}`
        return any
      }
      case "project":
      case "parent":
      case "item": {
        if (c.op === "null" || c.op === "not_null") return this.scalar(c.field === "item" ? "i.id" : `i.${c.field}`, c, String)
        const refs = this.list(c).filter((v) => v !== null)
        if (c.op === "under") {
          const parts = refs.map((v) => {
            const r = this.obj.resolveFor(this.ctx, c.field, v, this.spaces)
            this.args.push(r.path!, `${r.path!}\u{10ffff}`)
            return (r.size ?? 0) > UNDER_INDEXED ? `(+i.path >= ? AND +i.path < ?)` : `(i.path >= ? AND i.path < ?)`
          })
          return parts.length ? `(${parts.join(" OR ")})` : "0"
        }
        const col = c.field === "item" ? "i.id" : `i.${c.field}`
        return this.scalar(col, c, (v) => (v === null ? null : this.obj.resolveFor(this.ctx, c.field, v, this.spaces).ids[0]!))
      }
      case "initiative": {
        const ids = this.list(c).map((v) => this.obj.resolveFor(this.ctx, "item", v, this.spaces).ids[0]!)
        this.args.push(JSON.stringify(ids))
        const sql = `EXISTS (SELECT 1 FROM obj_initiative_projects ip JOIN obj_items p ON p.id = ip.project
          WHERE ip.initiative IN (SELECT value FROM json_each(?)) AND i.path >= p.path AND i.path < p.path || '\u{10ffff}')`
        return c.op === "neq" || c.op === "nin" ? `NOT ${sql}` : sql
      }
      case "cycle":
        if (c.op === "null" || c.op === "not_null") return this.scalar("i.cycle", c, String)
        if (c.op === "eq" || c.op === "in" || c.op === "neq" || c.op === "nin") {
          const ids = this.list(c).flatMap((v) => (v === null ? [] : this.obj.resolveFor(this.ctx, "cycle", v, this.spaces).ids))
          return this.scalar("i.cycle", { ...c, op: c.op === "eq" ? "in" : c.op === "neq" ? "nin" : c.op, value: ids }, String)
        }
        throw new RelayError("invalid_params", `cycle takes no ${c.op}`)
      case "milestone":
        return this.scalar("i.milestone", c, String)
      case "ext_key":
        return this.scalar("i.ext_key", c, String)
      case "external":
        return this.external(c)
      case "space":
        return this.scalar("i.space", c, (v) => this.obj.resolveFor(this.ctx, "space", v, this.spaces).ids[0]!)
      case "archived":
        return this.bool(c, `i.archived_at IS NOT NULL`)
      case "subscribed":
        this.args.push(this.ctx.caller.principal)
        return this.bool(c, `EXISTS (SELECT 1 FROM obj_subs s WHERE s.target = i.id AND s.principal = ?)`)
      case "blocked":
        return this.bool(
          c,
          `EXISTS (SELECT 1 FROM obj_relations r JOIN obj_items s ON s.id = r.src WHERE r.dst = i.id AND r.type = 'blocks' AND r.removed_at IS NULL AND s.state_cat NOT IN ('completed', 'canceled') AND s.archived_at IS NULL)`,
        )
      case "blocking":
        return this.bool(
          c,
          `EXISTS (SELECT 1 FROM obj_relations r JOIN obj_items d ON d.id = r.dst WHERE r.src = i.id AND r.type = 'blocks' AND r.removed_at IS NULL AND d.state_cat NOT IN ('completed', 'canceled') AND d.archived_at IS NULL)`,
        )
      case "needs_human": {
        const nh = this.needsHuman()
        this.args.push(...nh.args)
        return this.bool(c, nh.sql)
      }
    }
    throw new RelayError("invalid_params", `unknown filter field ${c.field}`)
  }
}

/** the days a cycle's history shows at most: the latest ones */
const HISTORY_DAYS = 400

/** what an event or view shows in place of an item its reader cannot read (SPEC 21.7) */
const HIDDEN_ITEM_TEXT = "an item you can't see"

/** the other items a change names: a relation's other end, a project's initiatives */
function eventRefs(changes: ObjEvent["changes"]): string[] {
  const out: string[] = []
  if (!changes) return out
  for (const side of [changes.relation?.from, changes.relation?.to]) {
    if (!isObj(side)) continue
    for (const k of ["to", "from"]) if (typeof side[k] === "string") out.push(side[k] as string)
  }
  for (const side of [changes.initiatives?.from, changes.initiatives?.to])
    if (Array.isArray(side)) for (const id of side) if (typeof id === "string") out.push(id)
  return out
}

/** whether an event as rendered for a reader hides an item from it */
export function objEventHides(event: { changes?: unknown } | null | undefined): boolean {
  const changes = event?.changes as ObjEvent["changes"] | undefined
  if (!changes) return false
  const hidden = (v: unknown) => isObj(v) && v.hidden === true
  for (const side of [changes.relation?.from, changes.relation?.to]) if (isObj(side) && (hidden(side.to) || hidden(side.from))) return true
  for (const side of [changes.initiatives?.from, changes.initiatives?.to]) if (Array.isArray(side) && side.some(hidden)) return true
  return false
}

/** changes with every reference to a hidden item replaced by `{hidden: true}` */
function hideRefs(changes: ObjEvent["changes"], hidden: Set<string>): ObjEvent["changes"] {
  if (!changes) return changes
  const hide = (v: unknown) => (typeof v === "string" && hidden.has(v) ? { hidden: true } : v)
  const out: NonNullable<ObjEvent["changes"]> = { ...changes }
  if (changes.relation) {
    const side = (x: unknown) =>
      isObj(x) ? { ...x, ...(x.to !== undefined ? { to: hide(x.to) } : {}), ...(x.from !== undefined ? { from: hide(x.from) } : {}) } : x
    out.relation = { from: side(changes.relation.from), to: side(changes.relation.to) }
  }
  if (changes.initiatives) {
    const list = (x: unknown) => (Array.isArray(x) ? x.map(hide) : x)
    out.initiatives = { from: list(changes.initiatives.from), to: list(changes.initiatives.to) }
  }
  return out
}

/** `text` with the short id `id` replaced wherever it stands alone */
function replaceShortId(text: string, id: string, by: string): string {
  return text.replace(new RegExp(`(?<![A-Za-z0-9-])${id.replace(/[-]/g, "\\-")}(?![0-9])`, "g"), by)
}

const ILL_FORMED = /\0|[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/

/** whether every string in a value, keys too, is free of U+0000 and unpaired surrogates */
export function wellFormed(v: unknown): boolean {
  if (typeof v === "string") return !ILL_FORMED.test(v)
  if (Array.isArray(v)) return v.every(wellFormed)
  if (isObj(v)) return Object.entries(v).every(([k, x]) => !ILL_FORMED.test(k) && wellFormed(x))
  return true
}

/** the spaces a cached result depends on, as `obj_idem.spaces` holds them; null for a row from before every named space was recorded */
function idemSpaces(text: string | null): string[] | null {
  if (!text) return null
  try {
    const v = JSON.parse(text) as unknown
    return isObj(v) && v.v === 2 && Array.isArray(v.spaces) ? (v.spaces as string[]) : null
  } catch {
    return null
  }
}

const idemSpacesText = (spaces: string[]): string => JSON.stringify({ v: 2, spaces })

/** the ids with `prefix` a value names anywhere, keys too */
/** fields that hold what a person wrote, never a reference the engine resolves */
const FREE_TEXT = new Set([
  "answer",
  "body",
  "children",
  "columns",
  "description",
  "external",
  "fields",
  "filter",
  "message",
  "meta",
  "name",
  "note",
  "q",
  "question",
  "request_note",
  "reason",
  "summary",
  "text",
  "title",
  "url",
])

/** the ids with `prefix` a value names as references, keys too: never inside a field of free text, nor inside what redaction already hid */
function namedIds(value: unknown, prefix: string, out: string[] = []): string[] {
  const re = new RegExp(`^${prefix}_[0-9a-z]{25}$`)
  const walk = (v: unknown) => {
    if (typeof v === "string") {
      if (re.test(v)) out.push(v)
    } else if (Array.isArray(v)) v.forEach(walk)
    else if (isObj(v) && v.hidden !== true)
      for (const [k, x] of Object.entries(v)) {
        if (re.test(k)) out.push(k)
        if (!FREE_TEXT.has(k) && !(k === "comment" && "request_seq" in v)) walk(x)
      }
  }
  walk(value)
  return out
}

/** an entry in an external system, as stored */
interface ExtRow {
  space: string
  target: string
  kind: string
  system: string
  ext_id: string
  url: string | null
  synced_version: string | null
  synced_at: number | null
}

type ExtInput = { id: string; url: string | null; synced_version: string | null; synced_at: number | null }

/** `external` as given: entries by system, null to remove one. `key` is an item's ext_key, and carries only its id */
function externalInput(v: unknown, item: boolean): Map<string, ExtInput | null> {
  if (!isObj(v)) throw new RelayError("invalid_params", "external is an object of system names")
  const out = new Map<string, ExtInput | null>()
  for (const [system, e] of Object.entries(v)) {
    if (!SYSTEM.test(system)) throw new RelayError("invalid_params", "a system name is 1 to 32 of a-z, 0-9 and -")
    if (system === "key" && !item) throw new RelayError("invalid_params", "external.key is an item's ext_key")
    if (e === null) {
      out.set(system, null)
      continue
    }
    if (!isObj(e)) throw new RelayError("invalid_params", `external.${system} is {id, url?, synced_version?, synced_at?} or null`)
    for (const k of Object.keys(e)) if (!EXT_FIELDS.has(k)) throw new RelayError("invalid_params", `external.${system} has no field ${k}`)
    if (system === "key") {
      if (Object.keys(e).some((k) => k !== "id")) throw new RelayError("invalid_params", "external.key carries only an id")
      if (typeof e.id !== "string" || !EXT_KEY.test(e.id)) throw new RelayError("invalid_params", "ext_key is up to 128 of letters, digits and ._:/#-, or null")
      out.set(system, { id: e.id, url: null, synced_version: null, synced_at: null })
      continue
    }
    if (typeof e.id !== "string" || !e.id || e.id.length > EXT_ID_CHARS)
      throw new RelayError("invalid_params", `external.${system}.id is 1 to ${EXT_ID_CHARS} characters`)
    const url = e.url ?? null
    if (url !== null && (typeof url !== "string" || url.length > 2048 || !httpUrl(url)))
      throw new RelayError("invalid_params", `external.${system}.url is an http(s) URL of at most 2048 characters, or null`)
    const version = e.synced_version ?? null
    if (version !== null && (typeof version !== "string" || !version || version.length > 128))
      throw new RelayError("invalid_params", `external.${system}.synced_version is 1 to 128 characters, or null`)
    const at = e.synced_at ?? null
    const ms = typeof at === "string" ? timestampMs(at) : Number.NaN
    if (at !== null && Number.isNaN(ms)) throw new RelayError("invalid_params", `external.${system}.synced_at is an RFC 3339 timestamp with an offset, or null`)
    out.set(system, { id: e.id, url, synced_version: version, synced_at: at === null ? null : ms })
  }
  return out
}

/** an http(s) URL with a host: `http[s]://[userinfo@]host[:port][/?#…]`, no whitespace or control characters */
function httpUrl(url: string): boolean {
  const m = /^https?:\/\/([^/?#]*)/i.exec(url)
  if (!m || /[\u0000-\u0020\u007f]/.test(url)) return false
  const authority = m[1]!.slice(m[1]!.lastIndexOf("@") + 1)
  const hp = /^(\[[0-9A-Fa-f:.]+\]|[\p{Alphabetic}\p{N}._~-]+)(?::(\d{1,5}))?$/u.exec(authority)
  return hp !== null && (hp[2] === undefined || Number(hp[2]) <= 65535) && (!hp[1]!.startsWith("[") || ipv6(hp[1]!))
}

function ipv6(bracketed: string): boolean {
  try {
    new URL(`http://${bracketed}/`)
    return true
  } catch {
    return false
  }
}

function extEntry(r: Pick<ExtRow, "ext_id" | "url" | "synced_version" | "synced_at">): ObjExternal {
  const out: ObjExternal = { id: r.ext_id }
  if (r.url !== null) out.url = r.url
  if (r.synced_version !== null) out.synced_version = r.synced_version
  if (r.synced_at !== null) out.synced_at = iso(r.synced_at)!
  return out
}

/** an object with its keys sorted, as servers answer maps keyed by system or field name */
const sortedKeys = <T>(map: Record<string, T>): Record<string, T> =>
  Object.fromEntries(Object.entries(map).sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)))
const sortedExternal = (map: ObjExternalMap): ObjExternalMap => sortedKeys(map)

/** a map with an item's ext_key as its `key` entry */
function withKey(map: ObjExternalMap, extKey: string | null): ObjExternalMap {
  const { key: _key, ...rest } = map
  return sortedExternal(extKey === null ? rest : { ...rest, key: { id: extKey } })
}

/** the entries of a target by system name, sorted, with an item's ext_key as `key` */
function externalMap(rows: ExtRow[], extKey: string | null = null): ObjExternalMap {
  return withKey(Object.fromEntries(rows.map((r) => [r.system, extEntry(r)])), extKey)
}

/** a map as it was before a change of it */
function rewound(map: ObjExternalMap, change: { from: unknown; to?: unknown }): ObjExternalMap {
  const out: ObjExternalMap = { ...map }
  for (const system of Object.keys(isObj(change.to) ? change.to : {})) delete out[system]
  for (const [system, e] of Object.entries(isObj(change.from) ? change.from : {})) out[system] = e as ObjExternal
  return sortedExternal(out)
}

/** a space's mirrors setting (SPEC 21.12) */
function mirrorsOf(v: unknown): Record<string, ObjMirrorSettings> {
  if (!isObj(v)) throw new RelayError("invalid_params", "mirrors is an object of system names")
  const entries = Object.entries(v)
  if (entries.length > EXTERNAL_MAX) throw new RelayError("invalid_params", `mirrors names at most ${EXTERNAL_MAX} systems`)
  const out: Record<string, ObjMirrorSettings> = {}
  for (const [system, m] of entries) {
    if (!SYSTEM.test(system)) throw new RelayError("invalid_params", "a system name is 1 to 32 of a-z, 0-9 and -")
    if (system === "key") throw new RelayError("invalid_params", "key is the import key, not a mirror")
    if (!isObj(m)) throw new RelayError("invalid_params", `mirrors.${system} is {enabled, direction, owns?}`)
    for (const k of Object.keys(m)) if (!MIRROR_KEYS.has(k)) throw new RelayError("invalid_params", `mirrors.${system} has no setting ${k}`)
    if (typeof m.enabled !== "boolean") throw new RelayError("invalid_params", `mirrors.${system}.enabled is a boolean`)
    if (m.direction !== "in" && m.direction !== "out" && m.direction !== "both")
      throw new RelayError("invalid_params", `mirrors.${system}.direction is in, out or both`)
    const entry: ObjMirrorSettings = { enabled: m.enabled, direction: m.direction }
    if (m.owns !== undefined) {
      if (!isObj(m.owns)) throw new RelayError("invalid_params", `mirrors.${system}.owns is an object of fields`)
      const owns: Record<string, "scp" | "external"> = {}
      for (const [field, owner] of Object.entries(m.owns)) {
        if (!MIRROR_FIELDS.has(field)) throw new RelayError("invalid_params", `mirrors.${system}.owns names no field ${field}`)
        if (owner !== "scp" && owner !== "external") throw new RelayError("invalid_params", `mirrors.${system}.owns.${field} is scp or external`)
        owns[field] = owner
      }
      entry.owns = sortedKeys(owns)
    }
    out[system] = entry
  }
  return sortedKeys(out)
}

/** a cursor's values: only what the engine itself writes into a cursor, a null, a finite number or a well-formed text */
function cursorValues(cursor: unknown, length: number): SqlValue[] {
  const values = decodeCursor(cursor, length)
  if (!values.every((v) => v === null || (typeof v === "number" && Number.isFinite(v)) || (typeof v === "string" && !ILL_FORMED.test(v))))
    throw new RelayError("invalid_params", "unknown or expired cursor: list again from the start")
  return values as SqlValue[]
}

/** a record list's cursor: a finite key and an id */
function recordCursor(cursor: unknown): [number, string] {
  const [key, id] = cursorValues(cursor, 2)
  if (typeof key !== "number" || !Number.isFinite(key) || typeof id !== "string")
    throw new RelayError("invalid_params", "unknown or expired cursor: list again from the start")
  return [key, id]
}

/** whether a filter has a condition on `field` */
function namesField(f: ObjFilter, field: string): boolean {
  if ("and" in f) return f.and.some((x) => namesField(x, field))
  if ("or" in f) return f.or.some((x) => namesField(x, field))
  if ("not" in f) return namesField(f.not, field)
  return f.field === field
}

export { parseObjQuery }
