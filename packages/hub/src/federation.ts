import { PART_VIEWS } from "./parts"
import {
  type ObjCaller,
  type ObjEndpointState,
  type ObjLimits,
  type ObjHost,
  type ObjPrincipalView,
  type Admission,
  ACCOUNT_HANDLE,
  admits,
  type Claim,
  cleanLabels,
  cleanText,
  type CoreOptions,
  effectiveSelector,
  type EndpointKind,
  type Shown,
  type EndpointRow,
  type EndpointView,
  type Envelope,
  findSecret,
  GONE_PREFIX,
  groupCapKey,
  HUMAN_HANDLE,
  HOP_FLOOR_MAX,
  LIMITS,
  parseTopic,
  type Published,
  type PublishResult,
  type TopicRow,
  MESSAGE_KINDS,
  type MessageRow,
  newId,
  one,
  type PolicySubject,
  PRESENCES,
  parseTimestamp,
  type Presence,
  randomHex,
  RelayCore,
  RelayError,
  type ScopeCap,
  type ScopeCaps,
  type ScopeDirection,
  type ScopeEntry,
  type ScopeNode,
  type ScopeRules,
  type ScopeSubject,
  type SendParams,
  type SendResult,
  STATUS_STATES,
  type SqlValue,
  type StatusState,
  SYSTEM_HANDLE,
  seqList,
  unreachable,
  harnessFits,
  keptHarness,
  validHandle,
  validHarness,
  validSelector,
  type Wake,
  WAKES,
  hasTopic,
  isLocalUser,
  LOCAL_USERS,
} from "@scp-dev/core"

export type RelayAuth = Envelope["from"]["auth"]

/** a machine name: one relay host of an account */
export const MACHINE_NAME = /^[a-z0-9][a-z0-9-]{0,31}$/

const REMOTE = /^[a-z0-9][a-z0-9._-]{0,63}\/([a-z0-9][a-z0-9._-]{0,62})?$/
const MESSAGE_ID = /^[a-z]{2,8}_[a-z0-9]{8,64}$/
const AUTHS: readonly RelayAuth[] = ["local-uid", "account", "account+bridge", "contact"]
/** a hibernated agent's shown wake, its provider's hook */
const HOOK_WAKE = /^hook:[a-z0-9][a-z0-9-]{0,31}$/

/** the topic a delivered message came through: a last segment `#<name>` */
const TOPIC_VIA = /^[^#]*#[a-z0-9][a-z0-9._-]{0,62}$/

/** the role a member whose membership ended keeps in the hub's member names */
export const MEMBER_ENDED = "ended"
export const DIRECTORY_MAX = 10_000
type MemberRow = { id: string; name: string; role: string | null; since: number | null }

/** a status message the hub's objectives sent: its item event in `obj`, from an objectives topic; its recipients are gated by space membership, not scope */
function objStatus(message: Envelope): boolean {
  return message.kind === "status" && message.obj !== undefined && typeof message.via === "string" && /#obj\./.test(message.via)
}

/** an account member as the host lists it: its id without the `mb_` prefix, its display name and its role */
export interface AccountMember {
  id: string
  name: string
  role: "owner" | "admin" | "member"
  /** Membership creation time in Unix milliseconds. Change it on rejoin. */
  since?: number
}

export interface FederatedOptions extends CoreOptions {
  /** this host's own machine name; addresses naming it stay local */
  machine?: string
  /** other names of the local user, such as the account handle once known */
  aliases?: string[]
  /** `from.auth` of senders whose row records none (default local-uid) */
  auth?: RelayAuth
  /** at most this many live endpoints, mirrored and claimed together */
  endpointCap?: number
  /** at most this many refusal audit rows a minute for each refusal code; the next one written counts those left out */
  refusalsPerMinute?: number
  /** the hosted relay's cross-account tables: messages from other accounts in xinbox, in one seq space with deliveries */
  xinbox?: boolean
  /**
   * a hub's global topics `<account>/#<name>`: whether a machine's endpoints may take part (null for the hub's own rows), and whether a
   * machine is a broker's, whose broker checks scope between its own endpoints
   */
  topics?: { admits: (machine: string | null) => boolean; bridged: (machine: string) => boolean }
  /** a hub's objectives: org spaces at `<account>/<space>`, with the account's members as principals `mb_<id>` (SPEC 21.1) */
  objectivesHub?: boolean
  /** The directory is authoritative even for agents on live connections. */
  authoritativeDirectory?: boolean
  reviews?: boolean
  /** on an objectives hub: the member who bound a machine (`actor` null for a personal account's owner), undefined for no binding */
  objBinder?: (machine: string) => { actor: string | null } | undefined
  objTombstone?: (machine: string) => { actor: string | null } | undefined
  objDirectClaim?: (machine: string, endpoint: string) => { actor: string | null } | undefined
  objChatLinked?: (machine: string, binding: string, link: string) => boolean
  /** on an objectives hub: its objectives limits over the defaults */
  objLimits?: Partial<ObjLimits>
}

interface FederatedRow extends EndpointRow {
  /** The direct claimant, the binder attesting a mirrored root, or the last controller at retirement. */
  obj_controller?: string | null
  remote: string | null
  auth: RelayAuth | null
  incarnation: string | null
  /** this machine's own agent: moves on when its caps loosen, so the incarnation it mirrors changes */
  scope_epoch: number | null
  /** this machine's own agent: the wire caps it mirrored last */
  mirrored_caps: string | null
  /** another machine's row: the presence its bridge mirrored last */
  mirrored_presence: Presence | null
  /** another machine's hibernated row whose machine waker accepted a wake: until when it shows waking */
  waking_until: number | null
  /** another machine's row: the activity time its bridge mirrored last */
  mirrored_active: number | null
}

/** own rules as they cross machines: selector lists per direction */
export interface MirrorRules {
  in?: string[]
  out?: string[]
}

/** caps and allowances as they cross machines: `by` and `via` name an endpoint of the same machine as `ep:<handle>`, else human, policy, inherited or gone */
export interface MirrorCaps {
  caps: ScopeCap[]
  allow?: Record<string, ScopeEntry[]>
}

/** an agent endpoint's place in its machine's tree, its rules and its caps; a field left out is unknown, or unchanged once known */
export interface MirrorScope {
  /** the root's handle on the same machine (a root's own) */
  tree?: string | null
  /** the parent's handle on the same machine; null for a root */
  parent_ep?: string | null
  /** 0 for a root; null when not known */
  depth?: number | null
  /** a parent on another machine of the account, `<machine>/<handle>`; null for none */
  parent_addr?: string | null
  rules?: MirrorRules | null
  caps?: MirrorCaps | null
  /**
   * changes when its machine released the endpoint and another took the handle, a new spawn took it over, or its caps loosened: the caps
   * seen before lapse. The part before the first "." names the holder: a change there also drops what a hub queued for the endpoint
   */
  incarnation?: string | null
}

/** an endpoint as another machine reports it: EndpointView-like, only the address's last segment is used as the handle */
export interface MirrorView extends MirrorScope {
  address: string
  kind: EndpointKind
  harness?: string | null
  model?: string | null
  cwd?: string | null
  labels?: Record<string, string>
  status?: { state: StatusState; note: string } | null
  presence?: Presence
  last_seen?: string | null
  title?: string | null
  /** an agent's {@link Wake}; a value this hub does not know is kept as none */
  wake?: string | null
  /** the handle the endpoint had before a rename: its mirror is renamed in place */
  was?: string
  /** an agent's last activity on its machine */
  active_at?: string | null
}

export interface RemoteView extends Omit<EndpointView, "depth">, MirrorScope {
  machine: string
}

interface Placement {
  tree: string | null
  parent_ep: string | null
  depth: number | null
}

interface ParsedScope {
  tree?: string | null
  parent?: string | null
  depth?: number | null
  parentAddr?: string | null
  rules?: MirrorRules | null
  caps?: ScopeCaps | null
  title?: string | null
  wake?: Wake | null
  incarnation?: string | null
}

type MirrorOptions = {
  full?: boolean
  auth?: RelayAuth
  seen?: Set<string>
  views?: number
  syncEndpoints?: number
  chatSources?: { binding: string; link: string }
}

type ChatReport = Exclude<ObjEndpointState["chatSource"], { unknown: true } | undefined>

function chatReport(value: unknown, kind: EndpointKind, incarnation?: string | null): ChatReport | undefined {
  if (value === undefined) return
  if (kind !== "agent") throw new RelayError("invalid_params", "only an agent reports a chat source")
  if (value === null) return null
  const { rev, harness, modes } = value as Record<string, unknown>
  if (
    incarnation === null ||
    (incarnation !== undefined && incarnation.indexOf(".") < 1) ||
    typeof value !== "object" ||
    Object.keys(value).length !== 3 ||
    typeof rev !== "string" ||
    !/^[0-9a-f]{32}$/.test(rev) ||
    typeof harness !== "string" ||
    !validHarness(harness) ||
    !Array.isArray(modes) ||
    !((modes.length === 1 && (modes[0] === "fork" || modes[0] === "seeded")) || (modes.length === 2 && modes[0] === "fork" && modes[1] === "seeded"))
  )
    throw new RelayError("invalid_params", "invalid chat source or missing holder")
  return { rev, harness, modes }
}

type ParsedView = {
  handle: string
  kind: EndpointKind
  harness: string | null
  model: string | null
  cwd: string | null
  labels: string
  status: { state: StatusState; note: string } | null
  presence: Presence
  lastSeen: number | null
  activeAt: number | null
  scope: ParsedScope
  was: string | null
  chatSource?: ChatReport | undefined
}

const UNKNOWN: Placement = { tree: null, parent_ep: null, depth: null }
const REFS = new Set(["human", "policy", "inherited", "gone"])
const INCARNATION = /^[A-Za-z0-9._:-]{1,128}$/
const SCOPE_BYTES = 16 * 1024

const XACCT_MIGRATION = [
  `CREATE TABLE IF NOT EXISTS xinbox (seq INTEGER PRIMARY KEY, id TEXT NOT NULL, from_account TEXT NOT NULL, client_id TEXT NOT NULL, endpoint TEXT NOT NULL, sender TEXT NOT NULL, message TEXT NOT NULL, thread TEXT NOT NULL, grant TEXT, expires_at INTEGER NOT NULL, at INTEGER NOT NULL, UNIQUE (from_account, client_id))`,
  `CREATE TABLE IF NOT EXISTS xcursor (endpoint TEXT PRIMARY KEY, acked_seq INTEGER NOT NULL, at INTEGER, old_seq INTEGER, old_at INTEGER) WITHOUT ROWID`,
  `CREATE TABLE IF NOT EXISTS xstate (key TEXT PRIMARY KEY, value TEXT) WITHOUT ROWID`,
  `CREATE TABLE IF NOT EXISTS xcounters (contact TEXT PRIMARY KEY, day INTEGER, sent INTEGER, at INTEGER) WITHOUT ROWID`,
  `CREATE INDEX IF NOT EXISTS xinbox_endpoint ON xinbox (endpoint, seq)`,
]

/**
 * how long an xinbox row outlives its receipt, and an acked one its ack (24 to about 48 h, by the cursor's checkpoint): the reply
 * grant, the dedupe of a retry and the recipient's rate counts read it
 */
const XINBOX_KEEP_MS = 86_400_000

/** the highest seq handed out so far: deliveries' and xinbox's, kept past purges by the acked cursors and the sweep's floor */
const SEQ_TOP = `MAX(COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'deliveries'), 0), COALESCE((SELECT MAX(seq) FROM xinbox), 0),
  COALESCE((SELECT MAX(acked_seq) FROM xcursor), 0), COALESCE((SELECT CAST(value AS INTEGER) FROM xstate WHERE key = 'seq_floor'), 0))`

/** a row of xinbox: a message from another account, its envelope as JSON */
export interface XInboxRow {
  seq: number
  id: string
  from_account: string
  client_id: string
  /** the id of the mirrored row it was delivered to, which a rename keeps and a new holder of the handle does not get */
  endpoint: string
  /** the sender's address in its account */
  sender: string
  message: string
  thread: string
  grant: string | null
  expires_at: number
  /** when it was received */
  at: number
}

/** a mirrored endpoint of this account as the cross-account checks see it */
export interface XEndpoint {
  id: string
  /** `<machine>/<handle>`, handle empty for a machine's human */
  remote: string
  machine: string
  handle: string
  kind: EndpointKind
  depth: number | null
  harness: string | null
  presence: Presence
}

export interface MirrorChange {
  view: RemoteView
  added: boolean
  presence: boolean
  status: boolean
  /** the handle a renamed mirror had */
  was?: string
}

export interface Delivery {
  seq: number
  /** `<machine>/<handle>` of the recipient, or null for a row of no machine */
  endpoint: string | null
  /** the recipient's endpoint id */
  recipient: string
  /** whether the recipient is a row its machine's bridge mirrors, not one a direct client claimed */
  mirrored: boolean
  message: Envelope
}

const machinePart = (remote: string): string => remote.slice(0, remote.indexOf("/"))
/** the bounds of every text that starts with `prefix`, so a range on an indexed column finds them without a scan */
export const prefixRange = (prefix: string): [string, string] => [prefix, prefix.slice(0, -1) + String.fromCharCode(prefix.charCodeAt(prefix.length - 1) + 1)]
/** a stand-in for another account's sender, `@<account>/...`: never a machine of this account */
const isForeign = (remote: string): boolean => remote.startsWith("@")
const foreignOf = (remote: string): string => remote.slice(1, remote.indexOf("/"))

/** an endpoint of another account as the scope check sees it: it matches only `acct:` selectors */
export function foreignNode(peer: { account: string; machine: string; handle: string }): ScopeNode {
  const address = `${peer.account}/${peer.machine}/${peer.handle || "me"}`
  return {
    id: `@${address}`,
    address,
    subject: { handle: peer.handle, harness: null, kind: peer.handle === "" ? "human" : "agent", labels: {}, account: peer.account },
    rules: {},
    caps: { caps: [], allow: {} },
    groups: [],
    policy: [],
  }
}
const handlePart = (remote: string): string => remote.slice(remote.indexOf("/") + 1)

/** RelayCore with endpoints of other machines: qualified addresses, mirrored and proxy rows, injection and forwarding records */
export class FederatedCore extends RelayCore {
  readonly machine: string | null
  private aliases: Set<string>
  private account: string | null = null
  private others = new Set<string>()
  private scope: string | null = null
  private readonly defaultAuth: RelayAuth
  private readonly endpointCap: number | null
  private readonly refusalsPerMinute: number | null
  private readonly refusals = new Map<string, { minute: number; written: number; suppressed: number }>()
  private readonly xinbox: boolean
  private readonly topicMachines: FederatedOptions["topics"] | null
  private xfrom: Set<string> | null = null
  /** per row, the latest activity this relay saw of another machine's endpoint; lost on restart, a full mirror refills it */
  private readonly observed = new Map<string, number>()
  /** while a mirror applies: the rows it read or wrote, by remote (null when there is none) and by id, kept current with its writes */
  private applying: { byRemote: Map<string, FederatedRow | null>; byId: Map<string, FederatedRow> } | null = null
  /** the mirrored agents observe() moved that were unreachable then, until surfaced() reads them */
  private readonly touched = new Set<string>()

  constructor(sql: ConstructorParameters<typeof RelayCore>[0], options: FederatedOptions) {
    super(sql, options)
    this.machine = options.machine ?? null
    this.aliases = new Set(options.aliases ?? [])
    this.defaultAuth = options.auth ?? "local-uid"
    this.endpointCap = options.endpointCap ?? null
    this.refusalsPerMinute = options.refusalsPerMinute ?? null
    this.xinbox = options.xinbox === true
    this.topicMachines = options.topics ?? null
    this.objHub = options.objectivesHub === true
    this.authoritativeDirectory = !!options.authoritativeDirectory
    this.reviewGuards = options.reviews !== false
    this.reviewReady = !!options.transaction && !!options.objBinder && this.reviewGuards
    this.objBinder = options.objBinder ?? (() => undefined)
    this.objTombstone = options.objTombstone
    this.objDirectClaim = options.objDirectClaim
    this.objChatLinked = options.objChatLinked
    this.objLimitsSet = options.objLimits ?? {}
  }

  private readonly objLimitsSet: Partial<ObjLimits>

  protected override objLimits(): Partial<ObjLimits> {
    return this.objLimitsSet
  }

  private readonly objHub: boolean
  private readonly reviewGuards: boolean
  private readonly reviewReady: boolean
  private readonly authoritativeDirectory: boolean
  private readonly objBinder: (machine: string) => { actor: string | null } | undefined
  private readonly objTombstone: FederatedOptions["objTombstone"]
  private readonly objDirectClaim: FederatedOptions["objDirectClaim"]
  private readonly objChatLinked: FederatedOptions["objChatLinked"]

  protected override objHome(): string {
    return this.objHub ? this.user : super.objHome()
  }

  protected override objIsHome(segment: string): boolean {
    return this.objHub ? segment === this.user || segment === "local" || segment === "me" : super.objIsHome(segment)
  }

  protected override objReviews(): boolean {
    return this.objHub ? this.reviewReady : super.objReviews()
  }

  protected override sqliteReviewGuards(): boolean {
    return this.reviewGuards
  }

  protected override objHumanCount(): number {
    if (!this.objHub) return super.objHumanCount()
    return one<{ n: number }>(this.sql, "SELECT COUNT(*) AS n FROM obj_member_names WHERE role IS NOT ?", MEMBER_ENDED)!.n
  }

  /** The outer hub write shares the core's revision and outbox rollback boundary. */
  identityTransaction<T>(write: () => T): T {
    return this.tx(write)
  }

  private binder(machine: string): string | null {
    return this.boundMember(this.objBinder(machine))
  }

  private boundMember(bound: { actor: string | null } | undefined): string | null {
    if (!bound) return null
    if (bound.actor !== null) return bound.actor === "0" ? null : `mb_${bound.actor}`
    return this.memberRole("mb_0") === "owner" ? "mb_0" : null
  }

  objectiveHolder(endpoint: string) {
    const machine = this.machineOf(endpoint)
    const row = machine
      ? one<{ token_id: string; actor_id: string | null; user_id: string | null; created_at: number; grant_binding: string | null }>(
          this.sql,
          "SELECT token_id, actor_id, user_id, created_at, grant_binding FROM machines WHERE name = ?",
          machine,
        )
      : null
    const bindingKey = row ? this.hash(JSON.stringify([machine, row.token_id, row.actor_id, row.user_id, row.created_at])) : null
    return { endpoint, member: this.objController(endpoint), binding: row?.grant_binding ?? null, bindingKey }
  }

  /** An untagged hold has the sender's address spelling, which can be a bare handle. */
  checkLegacyHold(address: unknown, machine: string | null, heldAt: number): boolean {
    const row = this.within(machine, () => this.resolve(address, true))
    return this.checkObjectiveHolder(this.address(row), undefined, row.id, heldAt)
  }

  /** A held address must still name the same endpoint and controller. */
  checkObjectiveHolder(address: unknown, prior: ReturnType<FederatedCore["objectiveHolder"]> | undefined, target?: string, heldAt?: number): boolean {
    const endpoint = prior?.endpoint ?? target ?? this.resolve(address).id
    if (this.objEndpointLive(endpoint) && this.addressOf(endpoint) === address) {
      if (prior) {
        const current = this.objectiveHolder(endpoint)
        const sameBinding = !!prior.bindingKey && prior.bindingKey === current.bindingKey && (prior.binding === null || prior.binding === current.binding)
        if (prior.member && current.member ? prior.member === current.member : sameBinding) return true
      } else if (heldAt !== undefined && this.legacyObjectiveHolder(endpoint, heldAt)) return true
    }
    this.audit("objectives_mail_dropped", endpoint, null, { deliveries: 1, reason: "carry" })
    return false
  }

  private legacyObjectiveHolder(endpoint: string, heldAt: number): boolean {
    const row = this.byId(endpoint) as FederatedRow | undefined
    if (!row || !Number.isSafeInteger(heldAt) || !Number.isSafeInteger(row.created_at) || row.created_at > heldAt) return false
    const machine = row.remote ? machinePart(row.remote) : null
    const changes = this.sql.all<{ at: number }>(
      `SELECT value AS at FROM hub_state WHERE key = ?
       UNION ALL SELECT created_at FROM machines WHERE name = ?
       UNION ALL SELECT at FROM machine_tombstones WHERE name = ? AND NOT EXISTS (SELECT 1 FROM machines WHERE name = ?)`,
      `obj_holder:${endpoint}`,
      machine,
      machine,
      machine,
    )
    return changes.every(({ at }) => Number.isSafeInteger(at) && at <= heldAt)
  }

  protected override objController(id: string): string | null {
    if (!this.objHub) return super.objController(id)
    if (id.startsWith("mb_")) return this.memberRow(id) ? id : null
    const row = this.byId(id) as FederatedRow | undefined
    if (!row?.remote || row.kind === "system" || isForeign(row.remote)) return null
    const binder = this.binder(machinePart(row.remote))
    if (row.auth === "account+bridge" && row.token_hash === null) return binder
    return row.token_hash && row.auth === "account" && row.obj_controller === binder ? binder : null
  }

  protected override objHost(): ObjHost {
    const host = super.objHost()
    if (this.objHub) host.contributionController = (id) => this.contributionController(id)
    return host
  }

  private contributionController(id: string): string | null {
    const live = this.objController(id)
    if (live || id.startsWith("mb_")) return live
    const row = this.byId(id) as FederatedRow | undefined
    if (!row || row.kind === "system") return null
    if (!row.remote && row.handle.startsWith(GONE_PREFIX)) return row.obj_controller ?? null
    if (row.remote && isForeign(row.remote)) {
      const account = foreignOf(row.remote)
      if (row.auth !== "contact" || !ACCOUNT_HANDLE.test(account) || this.isLocalUser(account)) return null
      const proxy = row.kind === "human" ? row.remote === `@${account}/me` : this.foreignAccount(row.remote.slice(1))
      return proxy ? `foreign:${account}` : null
    }
    if (row.kind !== "agent") return null
    if (row.obj_controller) return row.obj_controller
    if (!row.remote) return null
    const machine = machinePart(row.remote)
    if (row.auth === "account+bridge" && row.token_hash === null) return this.boundMember(this.objTombstone?.(machine))
    return this.boundMember(this.objDirectClaim?.(machine, id))
  }

  private replacing: Set<string> | null = null

  private invalidateRoots(ids: string[]): void {
    this.replacing = new Set(ids)
    try {
      this.objIdentityChanged(ids)
    } finally {
      this.replacing = null
    }
  }

  protected override objVerifiedRoot(id: string): boolean {
    if (this.replacing?.has(id)) return false
    if (!this.objHub) return super.objVerifiedRoot(id)
    const row = this.byId(id) as FederatedRow | undefined
    return !!row?.obj_controller && (!row.token_hash || !row.parent) && row.obj_controller === this.objController(id) && super.objVerifiedRoot(id)
  }

  private reviewParents: Map<string, FederatedRow> | null = null

  protected override objReviewPass(ids: string[], check: () => void): void {
    if (!this.objHub) {
      super.objReviewPass(ids, check)
      return
    }
    super.objReviewPass(ids, () => {
      const rows = this.sql.all<FederatedRow>(
        `WITH RECURSIVE path(id) AS (
          SELECT value FROM json_each(?)
          UNION SELECT e.parent_ep FROM path p JOIN endpoints e ON e.id = p.id WHERE e.parent_ep IS NOT NULL
          UNION SELECT a.id FROM path p JOIN endpoints e ON e.id = p.id JOIN endpoints a ON a.remote = e.parent_addr
        ) SELECT * FROM endpoints WHERE id IN path`,
        JSON.stringify(ids),
      )
      this.known(rows)
      this.reviewParents = new Map(rows.flatMap((row) => (row.remote ? [[row.remote, row]] : [])))
      try {
        check()
      } finally {
        this.reviewParents = null
      }
    })
  }

  protected override objDescendants(ids: string[]): string[] {
    if (!this.objHub) return super.objDescendants(ids)
    return this.sql
      .all<{ id: string }>(
        `WITH RECURSIVE below(id) AS (
        SELECT value FROM json_each(?)
        UNION SELECT e.id FROM endpoints e JOIN below b ON e.parent_ep = b.id
        UNION SELECT e.id FROM below b JOIN endpoints p ON p.id = b.id JOIN endpoints e ON e.parent_addr = p.remote
      ) SELECT id FROM below`,
        JSON.stringify(ids),
      )
      .map((r) => r.id)
  }

  private holders(ids: string[]): string[] {
    if (!ids.length) return []
    return this.sql
      .all<{ id: string }>(
        `WITH changed AS (SELECT value AS id FROM json_each(?))
       SELECT agent AS id FROM obj_items WHERE agent IN changed UNION SELECT owner FROM obj_items WHERE owner IN changed`,
        JSON.stringify(ids),
      )
      .map((r) => r.id)
  }

  private changing(ids: string[]): string[] {
    if (!ids.length || !this.objHub) return []
    const before = this.objDescendants(ids)
    for (const id of this.holders(ids)) this.objControllerChanged(id)
    return before
  }

  private changed(ids: string[], before: string[]): void {
    if (!this.objHub || !ids.length) return
    for (const id of this.holders(ids)) this.objControllerChanged(id)
    this.objIdentityChanged([...new Set([...before, ...ids])])
  }

  /** Capture the old binding before a revoke or a takeover, including holders without a round. */
  changeBindings(machines: string[], write: () => void): void {
    if (!this.objHub || !machines.length) {
      write()
      return
    }
    const rows = machines.flatMap((machine) =>
      this.sql.all<FederatedRow>("SELECT * FROM endpoints WHERE remote >= ? AND remote < ?", ...prefixRange(`${machine}/`)),
    )
    const ids = rows.map((r) => r.id)
    const before = this.changing(ids)
    for (const row of rows) {
      const prior = this.objController(row.id)
      if (prior && row.auth === "account+bridge") this.sql.all("UPDATE endpoints SET obj_controller = ? WHERE id = ?", prior, row.id)
    }
    write()
    // A replacement bridge must attest placement afresh.
    for (const machine of machines)
      if (this.objBinder(machine))
        this.sql.all("UPDATE endpoints SET obj_controller = NULL WHERE auth = 'account+bridge' AND remote >= ? AND remote < ?", ...prefixRange(`${machine}/`))
    this.dropObjectiveMail(ids, "reclaim")
    this.changed(ids, before)
  }

  private dropObjectiveMail(ids: string[], reason: "reclaim" | "member_ended" | "adoption", machine?: string): void {
    if (!ids.length) return
    // Binding changes already cleared the queue. An unchanged binding covers a missing claim member.
    const member = machine ? this.binder(machine) : null
    if (machine && !member && this.objBinder(machine)) return
    const changed = `SELECT id FROM endpoints WHERE id IN (SELECT value FROM json_each(?)) AND (? IS NULL OR obj_controller <> ?)`
    const args = [JSON.stringify(ids), member, member] as const
    // A held send may be the only mail for an endpoint.
    this.sql.all(`INSERT OR REPLACE INTO hub_state (key, value) SELECT 'obj_holder:' || id, ? FROM (${changed})`, this.now(), ...args)
    const dropped = this.sql.all<{ endpoint: string }>(
      `DELETE FROM deliveries WHERE endpoint IN (${changed}) AND message_id IN (SELECT id FROM messages WHERE obj IS NOT NULL) RETURNING endpoint`,
      ...args,
    )
    const counts = new Map<string, number>()
    for (const { endpoint } of dropped) counts.set(endpoint, (counts.get(endpoint) ?? 0) + 1)
    for (const [endpoint, deliveries] of counts) this.audit("objectives_mail_dropped", endpoint, null, { deliveries, reason })
  }

  private changeMembers(updates: MemberRow[]): void {
    if (!updates.length) return
    const prior = new Map(
      this.sql
        .all<MemberRow>("SELECT * FROM obj_member_names WHERE id IN (SELECT value FROM json_each(?))", JSON.stringify(updates.map((m) => m.id)))
        .map((m) => [m.id, m]),
    )
    const affected = new Set<string>()
    const ended = new Set<string>()
    for (const m of updates) {
      const old = prior.get(m.id)
      const rejoined = old?.since != null && old.since !== m.since
      if (old?.role !== m.role || rejoined) affected.add(m.id)
      if (old && old.role !== MEMBER_ENDED && (m.role === MEMBER_ENDED || rejoined)) ended.add(m.id)
    }
    const ids = [...affected]
    const lost: string[] = []
    if (affected.size) {
      for (const { id } of this.sql.all<{ id: string }>("SELECT id FROM endpoints WHERE kind = 'agent' AND remote IS NOT NULL")) {
        const owner = this.objController(id)
        if (owner && affected.has(owner)) ids.push(id)
        if (owner && ended.has(owner)) lost.push(id)
      }
    }
    const before = this.changing(ids)
    if (ended.size) {
      // Expose the gap even if the same member has already rejoined.
      this.sql.all("UPDATE obj_member_names SET role = ? WHERE id IN (SELECT value FROM json_each(?))", MEMBER_ENDED, JSON.stringify([...ended]))
      this.dropObjectiveMail(lost, "member_ended")
      this.objIdentityChanged(ids)
    }
    for (let i = 0; i < updates.length; i += 512)
      this.sql.all(
        `INSERT INTO obj_member_names (id, name, role, since, at)
      SELECT json_extract(value, '$.id'), json_extract(value, '$.name'), json_extract(value, '$.role'), json_extract(value, '$.since'), ?
      FROM json_each(?) WHERE true ON CONFLICT(id) DO UPDATE SET
      name = excluded.name, role = excluded.role, since = excluded.since, at = excluded.at`,
        this.now(),
        JSON.stringify(updates.slice(i, i + 512)),
      )
    this.changed(ids, before)
  }

  noteMember(member: Omit<MemberRow, "since">): void {
    this.tx(() => {
      const old = this.memberRow(member.id)
      if (old && old.name === member.name && old.role === member.role) return
      this.changeMembers([{ ...member, name: member.name.slice(0, 128), since: old?.since ?? null }])
    })
  }

  /** A complete snapshot, committed separately so even a refused RPC cannot undo a dismissal. */
  setObjDirectory(members: readonly AccountMember[]): void {
    if (members.length >= DIRECTORY_MAX) throw new RelayError("unavailable", "incomplete objectives directory")
    this.tx(() => {
      const previous = new Map(this.sql.all<MemberRow>("SELECT * FROM obj_member_names WHERE role IS NOT ?", MEMBER_ENDED).map((m) => [m.id, m]))
      const updates: MemberRow[] = []
      for (const m of members) {
        if (!m.id || m.id === "0") throw new RelayError("unavailable", "invalid directory member")
        const id = `mb_${m.id}`
        const name = m.name.slice(0, 128)
        const since = m.since ?? null
        const old = previous.get(id)
        previous.delete(id)
        if (!old || old.role !== m.role || old.name !== name || old.since !== since) updates.push({ id, name, role: m.role, since })
      }
      for (const m of previous.values()) updates.push({ ...m, role: MEMBER_ENDED })
      this.changeMembers(updates)
    })
  }

  endMember(id: string): void {
    const row = this.memberRow(id)
    if (row) this.noteMember({ id, name: row.name, role: MEMBER_ENDED })
  }

  memberRole(id: string): string | null | undefined {
    return this.memberRow(id)?.role
  }

  private memberRow(id: string): MemberRow | undefined {
    if (!this.objHub) return undefined
    return one<MemberRow>(this.sql, "SELECT id, name, role, since FROM obj_member_names WHERE id = ?", id)
  }

  override objPrincipal(id: string): ObjPrincipalView | null {
    if (!this.objHub) return super.objPrincipal(id)
    if (id.startsWith("mb_")) {
      const row = this.memberRow(id)
      return row && row.role !== MEMBER_ENDED ? { id, kind: "member", address: null, name: row.name } : null
    }
    const row = this.byId(id) as FederatedRow | undefined
    if (!row || row.kind === "human" || (row.remote && isForeign(row.remote))) return null
    if (row.kind === "agent" && row.remote) {
      const member = this.binder(machinePart(row.remote))
      if (!member) return null
      const role = this.memberRole(member)
      if (role === MEMBER_ENDED || (this.authoritativeDirectory && role === undefined)) return null
    }
    return super.objPrincipal(id)
  }

  protected override objResolve(input: string, caller?: ObjCaller): string | null {
    if (!this.objHub) return super.objResolve(input, caller)
    if (input.startsWith("member:"))
      return (
        one<{ id: string }>(this.sql, "SELECT id FROM obj_member_names WHERE name = ? AND role IS NOT ? ORDER BY rowid LIMIT 1", input.slice(7), MEMBER_ENDED)
          ?.id ?? null
      )
    if (input.startsWith("mb_")) return this.objPrincipal(input)?.id ?? null
    if (caller && (input === `${this.user}/` || input === this.humanId())) return this.objController(caller.principal)
    const id = super.objResolve(input)
    if (!id) return null
    if (this.byId(id)?.kind === "human") return this.objController(id)
    return this.objPrincipal(id)?.id ?? null
  }

  /** Only a legacy machine implies a session. A reporting link must still own the mirrored incarnation. */
  protected override objEndpoint(id: string): ObjEndpointState | null {
    const state = super.objEndpoint(id)
    if (!this.objHub || !state) return state
    const machine = this.machineOf(id)
    if (machine === null) return state
    const row = one<{ kind: string; objectives: number | null; grant_binding: string; chat_sources: string | null; report: string | null }>(
      this.sql,
      `SELECT m.kind, m.objectives, m.grant_binding, m.chat_sources, s.report FROM machines m
       JOIN endpoints e ON e.id = ?
       LEFT JOIN hub_chat_sources s ON s.endpoint = e.id AND s.remote = e.remote AND s.incarnation IS e.incarnation
         AND s.machine = m.name AND s.binding = m.grant_binding AND s.link = m.chat_sources
       WHERE m.name = ?`,
      id,
      machine,
    )
    if (row?.chat_sources) {
      if (!row.report || !this.objChatLinked?.(machine, row.grant_binding, row.chat_sources)) return { ...state, chatSource: { unknown: true } }
      return { ...state, chatSource: JSON.parse(row.report) as ChatReport, chatSourceLink: row.chat_sources }
    }
    if (state.session || state.transcript) return state
    return row && (row.kind === "client" || row.objectives === 1) ? { ...state, session: "on its machine" } : state
  }

  currentChatSource(id: string, link: string, rev: string, harness: string | null, mode: string): boolean {
    const state = this.objEndpoint(id)
    const report = state?.chatSource
    return (
      !!report && "rev" in report && state.chatSourceLink === link && report.rev === rev && report.harness === harness && report.modes.some((m) => m === mode)
    )
  }

  /** on a hub: a member's agents are those on the machines it bound, an agent's its spawn subtree */
  protected override objMyAgents(caller: ObjCaller): string[] | "all" {
    if (!this.objHub) return super.objMyAgents(caller)
    const agents = this.sql.all<{ id: string }>(`SELECT id FROM endpoints WHERE kind = 'agent'`).map((r) => r.id)
    if (caller.kind === "agent") {
      const host = this.objHost()
      return agents.filter((id) => id === caller.principal || host.ancestors(id).includes(caller.principal))
    }
    if (caller.kind !== "member") return "all"
    const actor = caller.principal === "mb_0" ? null : caller.principal.slice("mb_".length)
    const bound = new Map<string, boolean>()
    return agents.filter((id) => {
      const machine = this.machineOf(id)
      if (machine === null) return false
      if (!bound.has(machine)) bound.set(machine, this.objBinder(machine)?.actor === actor)
      return bound.get(machine)
    })
  }

  protected override objSteward(principal: string): boolean {
    if (principal.startsWith("mb_")) {
      const role = this.memberRole(principal)
      return role === "owner" || role === "admin"
    }
    return this.objHub ? false : super.objSteward(principal)
  }

  protected override objMachineOf(row: EndpointRow): string | null {
    return this.machineOf(row.id) ?? super.objMachineOf(row)
  }

  protected override topicName(address: unknown): string {
    if (!this.topicMachines) return super.topicName(address)
    const ref = parseTopic(address, [])
    if (ref.org === null || !(ref.org === this.user || this.aliases.has(ref.org))) throw unreachable(address)
    return ref.name
  }

  protected override topicAddress(name: string): string {
    return this.topicMachines ? `${this.user}/#${name}` : super.topicAddress(name)
  }

  /** on a hub: the account's own agents and humans, on a machine that takes topics */
  protected override topicLocal(row: EndpointRow): boolean {
    if (!this.topicMachines) return super.topicLocal(row)
    const remote = (row as FederatedRow).remote
    return (
      (row.kind === "agent" || row.kind === "human") &&
      !row.handle.startsWith(GONE_PREFIX) &&
      !(remote && isForeign(remote)) &&
      this.topicMachines.admits(remote ? machinePart(remote) : null)
    )
  }

  /** a contact's subscription to a topic open to all: one row per contact account and that account's endpoint id */
  xtopicSubscription(call: { method: string; topic: string; account: string; peer: string; address: string; muted?: boolean }): unknown {
    const missing = () => new RelayError("not_found", `no topic ${call.topic}`)
    if (!this.topicMachines) throw missing()
    const parsed = this.foreignAccount(call.address)
    if (!parsed || parsed.account !== call.account || parsed.handle === "") throw new RelayError("invalid_params", "the caller is not an agent of the contact")
    const topic = one<TopicRow>(this.sql, `SELECT * FROM topics WHERE name = ?`, this.topicName(call.topic))
    if (topic?.access !== "all") throw missing()
    const address = this.topicAddress(topic.name)
    const key = [topic.id, call.account, call.peer] as const
    const had = one<{ cursor: number }>(this.sql, `SELECT cursor FROM topic_xsubs WHERE topic = ? AND account = ? AND peer = ?`, ...key)
    switch (call.method) {
      case "subscribe": {
        if (had) {
          this.sql.all(`UPDATE topic_xsubs SET address = ? WHERE topic = ? AND account = ? AND peer = ?`, call.address, ...key)
          return { topic: address, cursor: had.cursor, replayed: 0 }
        }
        const n = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM topic_subs WHERE topic = ?`, topic.id)!.n + this.topicContactCount(topic)
        if (n >= this.rates.topicSubscribers)
          throw new RelayError("too_large", `${address} has ${n} subscribers, the most a topic takes (topicSubscribers ${this.rates.topicSubscribers})`)
        this.sql.all(
          `INSERT INTO topic_xsubs (topic, account, peer, address, cursor, muted, at) VALUES (?, ?, ?, ?, ?, 0, ?)`,
          ...key,
          call.address,
          topic.seq,
          this.now(),
        )
        this.audit("topic_sub", null, topic.id, { topic: address, contact: call.address })
        return { topic: address, cursor: topic.seq, replayed: 0 }
      }
      case "unsubscribe":
        if (had) this.sql.all(`DELETE FROM topic_xsubs WHERE topic = ? AND account = ? AND peer = ?`, ...key)
        return { unsubscribed: had !== undefined }
      case "mute":
        if (!had) throw new RelayError("invalid_params", `you are not subscribed to ${address}`)
        if (typeof call.muted !== "boolean") throw new RelayError("invalid_params", "muted is true or false")
        this.sql.all(`UPDATE topic_xsubs SET muted = ? WHERE topic = ? AND account = ? AND peer = ?`, call.muted ? 1 : 0, ...key)
        return { topic: address, muted: call.muted }
    }
    throw new RelayError("invalid_params", "method is subscribe, unsubscribe or mute")
  }

  protected override topicContacts(topic: TopicRow, sender: EndpointRow): { contacts: NonNullable<Published["contacts"]>; refused: number } {
    if (!this.topicMachines || topic.access !== "all") return { contacts: [], refused: 0 }
    const byAccount = new Map<string, string[]>()
    const muted = new Map<string, string[]>()
    let refused = 0
    for (const row of this.sql.all<{ account: string; peer: string; address: string; muted: number }>(
      `SELECT account, peer, address, muted FROM topic_xsubs WHERE topic = ? ORDER BY at, peer`,
      topic.id,
    )) {
      if (row.muted === 1) {
        muted.set(row.account, [...(muted.get(row.account) ?? []), row.peer])
        continue
      }
      const target = this.foreignAccount(row.address)
      if (!target || !this.crossAdmission(sender.id, "out", target).ok) {
        refused++
        continue
      }
      byAccount.set(row.account, [...(byAccount.get(row.account) ?? []), row.peer])
    }
    this.sql.all(`UPDATE topic_xsubs SET cursor = ? WHERE topic = ? AND muted = 0`, topic.seq + 1, topic.id)
    const accounts = [...new Set([...byAccount.keys(), ...muted.keys()])]
    return {
      contacts: accounts.map((account) => ({
        account,
        endpoints: byAccount.get(account) ?? [],
        ...(muted.has(account) ? { muted: muted.get(account)! } : {}),
      })),
      refused,
    }
  }

  /** drops contact subscriptions their own hub reported gone: endpoints it no longer has */
  dropContactSubscribers(topic: string, account: string, peers: string[]): void {
    if (!this.topicMachines || !peers.length) return
    this.sql.all(
      `DELETE FROM topic_xsubs WHERE topic = (SELECT id FROM topics WHERE name = ?) AND account = ? AND peer IN (SELECT value FROM json_each(?))`,
      this.topicName(topic),
      account,
      JSON.stringify(peers),
    )
  }

  protected override topicContactCount(topic: TopicRow): number {
    return this.topicMachines ? one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM topic_xsubs WHERE topic = ?`, topic.id)!.n : 0
  }

  protected override dropTopicContacts(topic: TopicRow, narrowed: boolean): void {
    if (this.topicMachines && (!narrowed || topic.access !== "all")) this.sql.all(`DELETE FROM topic_xsubs WHERE topic = ?`, topic.id)
  }

  /** on a hub, descent follows parents on one machine and links across machines */
  protected override topicBelow(row: EndpointRow, ancestor: EndpointRow): boolean {
    if (!this.topicMachines) return super.topicBelow(row, ancestor)
    return row.id !== ancestor.id && this.reachesUp(row, new Set([ancestor.id]))
  }

  protected override topicSameTree(row: EndpointRow, owner: EndpointRow): boolean {
    if (!this.topicMachines) return super.topicSameTree(row, owner)
    return this.reachesUp(row, new Set([this.topOf(owner).id]))
  }

  /**
   * on a hub, a subscriber on the publisher's own machine is left to that machine's broker, which knows the trees the hub sees only as
   * mirrored rows and checks scope again when the delivery arrives
   */
  protected override topicScopeRefusal(sender: EndpointRow, row: EndpointRow, unverified: boolean): string | null {
    const [a, b] = [(sender as FederatedRow).remote, (row as FederatedRow).remote]
    if (this.topicMachines && a && b && !isForeign(a) && !isForeign(b) && machinePart(a) === machinePart(b) && this.topicMachines.bridged(machinePart(a)))
      return null
    return super.topicScopeRefusal(sender, row, unverified)
  }

  /** drops a machine's unread topic deliveries (xinbox too) and topic subscriptions, keeps objectives mail and returns both counts */
  dropTopicMail(machine: string): { deliveries: number; subscriptions: number } {
    const [from, to] = prefixRange(`${machine}/`)
    const endpoints = `SELECT id FROM endpoints WHERE remote >= ? AND remote < ?`
    const deleted = () => one<{ n: number }>(this.sql, `SELECT changes() AS n`)!.n
    // a virtual item topic in via marks objectives mail even without an obj tag
    this.sql.all(
      `DELETE FROM deliveries WHERE acked_at IS NULL AND endpoint IN (${endpoints})
       AND EXISTS (SELECT 1 FROM messages WHERE id = deliveries.message_id
         AND obj IS NULL AND instr(via, '/#') > 1 AND instr(via, '/#obj.') = 0)`,
      from,
      to,
    )
    let deliveries = deleted()
    if (this.xinbox) {
      this.xfloor()
      this.sql.all(
        `DELETE FROM xinbox WHERE endpoint IN (${endpoints})
         AND json_type(message, '$.obj') IS NULL AND json_type(message, '$.via') = 'text'
         AND instr(json_extract(message, '$.via'), '/#') > 1 AND instr(json_extract(message, '$.via'), '/#obj.') = 0
         AND seq > COALESCE((SELECT acked_seq FROM xcursor WHERE xcursor.endpoint = xinbox.endpoint), 0)`,
        from,
        to,
      )
      deliveries += deleted()
    }
    this.sql.all(`DELETE FROM topic_subs WHERE endpoint IN (${endpoints})`, from, to)
    return { deliveries, subscriptions: deleted() }
  }

  /** the topmost row above `row`, following parents on its machine and a link across machines */
  private topOf(row: EndpointRow): EndpointRow {
    const seen = new Set<string>()
    let at = row
    for (;;) {
      seen.add(at.id)
      const up = at.parent_ep ? this.byId(at.parent_ep) : at.parent_addr ? this.byKey(at.parent_addr) : undefined
      if (!up || seen.has(up.id) || seen.size > LIMITS.depthMax * 4) return at
      at = up
    }
  }

  protected override migrateSchema(): void {
    super.migrateSchema()
    const columns = this.sql.all<{ name: string }>(`PRAGMA table_info(endpoints)`).map((c) => c.name)
    if (!columns.includes("remote")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN remote TEXT`)
    this.hasRemote = true
    if (this.objHub) {
      if (!columns.includes("obj_controller")) this.sql.all("ALTER TABLE endpoints ADD COLUMN obj_controller TEXT")
      this.sql.all("CREATE INDEX IF NOT EXISTS endpoints_parent_addr ON endpoints(parent_addr) WHERE parent_addr IS NOT NULL")
      this.sql.all("CREATE TABLE IF NOT EXISTS obj_member_names (id TEXT PRIMARY KEY, name TEXT NOT NULL, role TEXT, at INTEGER NOT NULL, since INTEGER)")
      if (!this.sql.all<{ name: string }>("PRAGMA table_info(obj_member_names)").some((c) => c.name === "since"))
        this.sql.all("ALTER TABLE obj_member_names ADD COLUMN since INTEGER")
    }
    if (!columns.includes("auth")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN auth TEXT`)
    if (!columns.includes("incarnation")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN incarnation TEXT`)
    if (!columns.includes("scope_epoch")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN scope_epoch INTEGER`)
    if (!columns.includes("mirrored_caps")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN mirrored_caps TEXT`)
    if (!columns.includes("mirrored_presence")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN mirrored_presence TEXT`)
    if (!columns.includes("waking_until")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN waking_until INTEGER`)
    if (!columns.includes("mirrored_active")) this.sql.all(`ALTER TABLE endpoints ADD COLUMN mirrored_active INTEGER`)
    this.sql.all(`CREATE UNIQUE INDEX IF NOT EXISTS endpoints_remote ON endpoints (remote) WHERE remote IS NOT NULL`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS endpoints_mirror ON endpoints (
          CASE WHEN kind != 'agent' OR COALESCE(connections,0) > 0 OR COALESCE(wakers,0) > 0
               THEN 9223372036854775807
               ELSE MAX(created_at, COALESCE(last_seen,0), COALESCE(hook_seen,0), COALESCE(last_received_at,0), COALESCE(mail_at,0)) END,
          created_at, id
        ) WHERE remote IS NULL AND kind != 'system' AND substr(handle,1,5) != 'gone:' AND substr(handle,1,6) != '_gone_'`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS endpoints_waking ON endpoints (waking_until) WHERE waking_until IS NOT NULL`)
    this.sql.all(`CREATE INDEX IF NOT EXISTS deliveries_unacked ON deliveries (expires_at, endpoint) WHERE acked_at IS NULL`)
    if (this.topicMachines)
      this.sql.all(
        `CREATE TABLE IF NOT EXISTS topic_xsubs (topic TEXT NOT NULL, account TEXT NOT NULL, peer TEXT NOT NULL, address TEXT NOT NULL, cursor INTEGER NOT NULL, muted INTEGER NOT NULL, at INTEGER NOT NULL, PRIMARY KEY (topic, account, peer)) WITHOUT ROWID`,
      )
    if (this.xinbox) {
      for (const statement of XACCT_MIGRATION) this.sql.all(statement)
      this.migrateXinboxIds()
    }
  }

  /** xinbox and xcursor rows keyed by `<machine>/<handle>`, from before they were keyed by endpoint id, moved to the row holding it */
  private migrateXinboxIds(): void {
    const name = "xinbox_endpoint_ids"
    if (one(this.sql, `SELECT name FROM relay_migrations WHERE name = ?`, name)) return
    for (const table of ["xinbox", "xcursor"])
      this.sql.all(
        `UPDATE ${table} SET endpoint = (SELECT e.id FROM endpoints e WHERE e.remote = ${table}.endpoint)
         WHERE endpoint IN (SELECT remote FROM endpoints WHERE remote IS NOT NULL)`,
      )
    this.sql.all(`INSERT INTO relay_migrations (name, at) VALUES (?, ?)`, name, this.now())
  }

  /** a row that cross-account mail was delivered to stays while xinbox keeps that mail, so the mail never outlives the row it follows */
  protected override purgeKeeps(): string {
    return this.xinbox ? "id IN (SELECT endpoint FROM xinbox)" : "0"
  }

  protected override unreadCounts(now: number): { endpoint: string; n: number }[] {
    return this.sql.all(
      `SELECT endpoint, COUNT(*) AS n FROM deliveries INDEXED BY deliveries_unacked WHERE acked_at IS NULL AND expires_at > ? GROUP BY endpoint`,
      now,
    )
  }

  /** with xinbox, a delivery takes the next seq past xinbox's too, so a bridge's replay and ack cursor stay one space */
  protected override insertDelivery(messageId: string, endpoint: string, expiresAt: number): number {
    if (!this.xinbox) return super.insertDelivery(messageId, endpoint, expiresAt)
    const seq = one<{ seq: number }>(
      this.sql,
      `INSERT INTO deliveries (seq, message_id, endpoint, expires_at) VALUES (1 + ${SEQ_TOP}, ?, ?, ?) RETURNING seq`,
      messageId,
      endpoint,
      expiresAt,
    )!.seq
    this.mailed(endpoint)
    return seq
  }

  /** another machine's row's activity seen here is kept in memory, never written per event */
  protected override mailed(endpoint: string): void {
    if ((this.byId(endpoint) as FederatedRow | undefined)?.remote) this.observe(endpoint)
    else super.mailed(endpoint)
  }

  /** records activity of another machine's row seen here: a message routed from or to it, or an event naming it */
  observe(endpoint: string, at = this.now()): void {
    const was = this.observed.get(endpoint)
    if ((was ?? 0) >= at) return
    const now = this.now()
    if (!this.touched.has(endpoint) && (was === undefined || now - was >= this.historicAfterS * 1000)) {
      const row = this.byId(endpoint) as FederatedRow | undefined
      if (row?.remote && !isForeign(row.remote) && this.unreachable(row, now)) this.touched.add(endpoint)
    }
    this.observed.set(endpoint, at)
  }

  /**
   * the mirrored agents that activity seen here made reachable since the last call, which hello and full announcements left out until
   * then: by machine, each after its parents on that machine
   */
  surfaced(): Map<string, RemoteView[]> {
    const out = new Map<string, RemoteView[]>()
    if (!this.touched.size) return out
    const now = this.now()
    const listed = new Set<string>()
    for (const id of this.touched) {
      const row = this.byId(id) as FederatedRow | undefined
      if (!row?.remote || this.unreachable(row, now)) continue
      const machine = machinePart(row.remote)
      const chain: FederatedRow[] = []
      for (
        let at: FederatedRow | undefined = row;
        at?.remote && machinePart(at.remote) === machine && !listed.has(at.id) && !chain.some((r) => r.id === at!.id);
        at = at.parent_ep ? (this.byId(at.parent_ep) as FederatedRow | undefined) : undefined
      )
        chain.unshift(at)
      const views = out.get(machine) ?? []
      for (const link of chain) {
        listed.add(link.id)
        views.push(this.remoteView(link))
      }
      out.set(machine, views)
    }
    this.touched.clear()
    return out
  }

  /**
   * a mirrored row's activity is what its machine mirrored (its last_seen when it mirrored none) and what this relay saw of it; a row a
   * direct client holds here is active as a local one
   */
  protected override activeAt(row: EndpointRow): number {
    const { remote, token_hash: held, mirrored_active: mirrored } = row as FederatedRow
    const seen = this.observed.get(row.id) ?? 0
    if (!remote || held !== null) return Math.max(super.activeAt(row), seen)
    return Math.max(mirrored ?? row.last_seen ?? row.created_at, seen)
  }

  /** whether another machine's row is a root: its machine placed it at depth 0, or a direct client claimed it here */
  private placedRoot(row: EndpointRow): boolean {
    return row.parent_ep === null && (row.depth === 0 || row.token_hash !== null)
  }

  setAliases(aliases: string[]): void {
    this.aliases = new Set(aliases)
  }

  /** the account handle every machine of the account renders under, `<account>/<machine>/<handle>`, and the machines another member bound */
  setOthers(account: string, machines: Iterable<string>): void {
    this.account = account
    this.others = new Set(machines)
  }

  /** whether `machine` is another member's: it renders under the account handle */
  setOther(machine: string, other: boolean): void {
    if (other) this.others.add(machine)
    else this.others.delete(machine)
  }

  /** how this host renders `<machine>/<handle>` of its own account: under the account handle, `me/` until a hub names it */
  remoteAddress(remote: string): string {
    return `${this.account || (isLocalUser(this.user) ? "me" : this.user)}/${remote}`
  }

  protected override remoteKey(row: EndpointRow): string | null {
    const remote = (row as FederatedRow).remote
    return remote && !isForeign(remote) ? remote : null
  }

  protected override ownMemberRow(row: EndpointRow): boolean {
    const remote = (row as FederatedRow).remote
    return !remote || (!isForeign(remote) && !this.others.has(machinePart(remote)))
  }

  /** runs `fn` with unqualified handles resolving on `machine`: a direct client's own namespace on the hub */
  within<T>(machine: string | null, fn: () => T): T {
    const previous = this.scope
    this.scope = machine
    try {
      return fn()
    } finally {
      this.scope = previous
    }
  }

  // addresses

  /** the hub-side address (`<machine>/<handle>`) an address names, another account's as it is, or null when it is on this machine */
  route(address: unknown): string | null {
    if (this.foreignAccount(address)) return String(address).trim()
    const { machine, handle } = this.locate(address)
    return machine === null ? null : `${machine}/${handle}`
  }

  /** whether an address names an endpoint on another machine or of another account; malformed addresses are not remote */
  isRemote(address: unknown): boolean {
    try {
      return this.route(address) !== null
    } catch {
      return false
    }
  }

  /** the local endpoint id a hub delivery for `<machine>/<handle>` is for */
  localTarget(target: unknown): string {
    if (typeof target !== "string" || !REMOTE.test(target) || machinePart(target) !== this.machine)
      throw new RelayError("not_found", `no endpoint ${String(target)} on this machine`)
    const handle = handlePart(target)
    const row = this.localHandle(handle, true)
    if (!row) throw new RelayError("not_found", `no endpoint ${target} on this machine`)
    return row.id
  }

  /** the live row of `<machine>/<handle>`, for a bridge acting on its own machine's endpoints */
  remoteEndpoint(machine: string, handle: unknown): string {
    if (typeof handle !== "string" || handle.includes("/")) throw new RelayError("invalid_params", "from is a handle on the bridge's own machine")
    const row = this.byRemote(`${machine}/${handle}`)
    if (!row) throw new RelayError("not_found", `no endpoint ${machine}/${handle}`)
    return row.id
  }

  objectiveSender(machine: string, handle: unknown): string {
    const id = this.remoteEndpoint(machine, handle)
    const row = this.byId(id) as FederatedRow
    if (row.token_hash !== null || row.auth !== "account+bridge" || row.kind !== (handle === "" ? "human" : "agent"))
      throw new RelayError("unauthorized", "the endpoint is not a bridge mirror")
    return id
  }

  /** A bridge can attest only a mirror of the holder it spent the grant for. */
  grantMirror(machine: string, handle: string, holder: string | undefined): string {
    const row = this.byRemote(`${machine}/${handle}`)
    if (!row) throw new RelayError("unavailable", "waiting for the grant mirror", 1)
    if (
      row.token_hash !== null ||
      row.auth !== "account+bridge" ||
      (handle === "" ? row.kind !== "human" : row.kind !== "agent" || !row.incarnation?.startsWith(`${holder}.`))
    )
      throw new RelayError("unauthorized", "the grant mirror or its holder changed")
    return row.id
  }

  grantObjective(value: unknown): { item?: string; kind?: "issue" | "project"; brief?: string } {
    const text = this.objectiveParam(value)
    if (!text || text === "false") throw new RelayError("invalid_params", "a grant mapping requires an objective")
    const objective = JSON.parse(text) as { item?: string; kind?: "issue" | "project"; brief?: string }
    const { item } = objective
    if (item?.includes("/") && !item.startsWith(`${this.user}/`)) throw new RelayError("invalid_params", "the objective must belong to this account")
    return objective
  }

  /** the machine an endpoint row belongs to, or null for a row of this host */
  machineOf(endpoint: string): string | null {
    const row = this.byId(endpoint) as FederatedRow | undefined
    return row?.remote ? machinePart(row.remote) : null
  }

  /** `<account>/<machine>/<handle>` of another account (handle empty for its machine's human, `me`), or null for any other address */
  foreignAccount(address: unknown): { account: string; machine: string; handle: string } | null {
    if (typeof address !== "string") return null
    const parts = address.trim().split("/")
    if (parts.length !== 3) return null
    const [account, machine, handle] = parts as [string, string, string]
    if (this.isLocalUser(account) || !ACCOUNT_HANDLE.test(account) || !MACHINE_NAME.test(machine)) return null
    if (handle !== "me" && handle !== "" && !validHandle(handle)) return null
    return { account, machine, handle: handle === "me" ? "" : handle }
  }

  private isLocalUser(part: string): boolean {
    return isLocalUser(part) || part === this.user || this.aliases.has(part)
  }

  /** whether an endpoint of another account `part` ever reached this relay, so `<part>/me` is that account's human */
  private knownAccount(part: string): boolean {
    return (
      !this.isLocalUser(part) &&
      ACCOUNT_HANDLE.test(part) &&
      one(this.sql, `SELECT 1 FROM endpoints WHERE remote >= ? AND remote < ? LIMIT 1`, ...prefixRange(`@${part}/`)) !== undefined
    )
  }

  private locate(address: unknown): { machine: string | null; handle: string } {
    if (typeof address !== "string" || !address.trim()) throw new RelayError("invalid_params", "an address is machine/handle, user/handle, or a handle")
    const text = address.trim()
    const parts = text.split("/")
    if (hasTopic(text)) throw unreachable(text)
    let machine: string | null
    let handle: string
    if (parts.length === 1) [machine, handle] = [null, parts[0]!]
    else if (parts.length === 2 && parts[1] === "me" && this.knownAccount(parts[0]!))
      throw new RelayError(
        "invalid_params",
        `${text} is account ${parts[0]}'s human, which takes no messages yet; message one of its endpoints (${parts[0]}/<machine>/<handle>)`,
      )
    else if (parts.length === 2) [machine, handle] = [this.isLocalUser(parts[0]!) ? null : parts[0]!, parts[1]!]
    else if (parts.length === 3 && this.isLocalUser(parts[0]!)) [machine, handle] = [parts[1]!, parts[2]!]
    else throw unreachable(text)
    if (machine !== null && handle === "me") handle = ""
    if (machine === null && this.scope !== null && handle !== "") machine = this.scope
    if (machine !== null && machine === this.machine) machine = null
    return { machine, handle }
  }

  protected override resolve(address: unknown, message = false): EndpointRow {
    const { machine, handle } = this.locate(address)
    const text = String(address).trim()
    if (machine === null) {
      const row = this.localHandle(handle, message)
      if (!row) throw unreachable(text)
      return row
    }
    const row = this.byRemote(`${machine}/${handle}`)
    if (!row) throw unreachable(text)
    return row
  }

  protected override addressUsers(): string[] {
    return [this.user, ...LOCAL_USERS, ...this.aliases]
  }

  protected override localRow(row: EndpointRow): boolean {
    return !(row as FederatedRow).remote
  }

  /** `<machine>/<handle>` of a row of this account: a mirrored row's remote, a local one's on this machine; null for another account's or without a machine */
  private keyOf(row: EndpointRow): string | null {
    const remote = (row as FederatedRow).remote
    if (remote) return isForeign(remote) ? null : remote
    return this.machine === null ? null : `${this.machine}/${row.handle}`
  }

  /** the row `<machine>/<handle>` names: a local one on this machine, else a mirrored one */
  private byKey(key: string): EndpointRow | undefined {
    if (!REMOTE.test(key)) return undefined
    const handle = handlePart(key)
    if (machinePart(key) === this.machine) return validHandle(handle) ? this.byHandle(handle) : undefined
    return this.reviewParents ? this.reviewParents.get(key) : this.byRemote(key)
  }

  /** whether walking up from `start` (local and mirrored parents, then a link across machines) reaches a row whose key or id is in `targets` */
  private reachesUp(start: EndpointRow, targets: Set<string>): boolean {
    const seen = new Set<string>()
    let row: EndpointRow | undefined = start
    while (row && !seen.has(row.id) && seen.size <= LIMITS.depthMax * 4) {
      seen.add(row.id)
      const key = this.keyOf(row)
      if (targets.has(row.id) || (key !== null && targets.has(key))) return true
      row = row.parent_ep ? this.byId(row.parent_ep) : row.parent_addr ? this.byKey(row.parent_addr) : undefined
    }
    return false
  }

  /** on a hub, a tree member's descendants include those linked to it across machines (`parent_addr`) */
  protected override objAncestors(start: EndpointRow): string[] {
    if (!this.objHub) return super.objAncestors(start)
    const out: string[] = []
    const seen = new Set([start.id])
    let row: EndpointRow | undefined = start
    while (row) {
      row = row.parent_ep ? this.byId(row.parent_ep) : row.parent_addr ? this.byKey(row.parent_addr) : undefined
      if (row?.kind !== "agent" || !this.keyOf(row) || seen.has(row.id)) break
      seen.add(row.id)
      out.push(row.id)
    }
    return out
  }

  /** a parent on another machine is a mirrored agent of this account that neither is nor sits under the child or one of its descendants */
  protected override linkAcross(row: EndpointRow, parent: EndpointRow): string {
    const remote = (parent as FederatedRow).remote
    if (!remote || isForeign(remote) || parent.kind !== "agent" || handlePart(remote) === "")
      throw new RelayError("invalid_params", "the parent is an agent endpoint of this account")
    if (row.parent_addr === remote) return remote
    const below = this.sql.all<{ id: string }>(`SELECT id FROM endpoints WHERE tree = ?`, row.id).map((r) => r.id)
    const key = this.keyOf(row)
    if (this.reachesUp(parent, new Set([row.id, ...below, ...(key === null ? [] : [key])])))
      throw new RelayError("scope_refused", `${this.address(parent)} sits under ${this.address(row)}: a session cannot go under its own descendant`)
    return remote
  }

  protected override renamedHandle(from: string, to: string): void {
    if (this.machine !== null) this.sql.all(`UPDATE endpoints SET parent_addr = ? WHERE parent_addr = ?`, `${this.machine}/${to}`, `${this.machine}/${from}`)
  }

  protected override linkedAcross(a: EndpointRow, b: EndpointRow): boolean {
    const [ka, kb] = [this.keyOf(a), this.keyOf(b)]
    return (a.parent_addr !== null && a.parent_addr === kb) || (b.parent_addr !== null && b.parent_addr === ka)
  }

  protected override linkedParent(row: EndpointRow, shown?: Shown): string | null {
    const key = row.parent_addr
    if (!key) return null
    const parent = this.byKey(key)
    if (parent) return shown && !shown.has(parent.id) ? null : this.address(parent)
    return shown ? null : this.remoteAddress(key)
  }

  /**
   * a live mirrored row shows the presence its machine mirrored, not one its last_seen decays to here; a hibernated one stays hibernated with
   * its hook wake after its bridge closed, and `waking` while a wake its machine waker accepted has not timed out
   */
  protected override view(row: EndpointRow, shown?: Shown): EndpointView {
    const view = super.view(row, shown)
    const { remote, mirrored_presence: mirrored, waking_until: waking } = row as FederatedRow
    if (remote && mirrored === "hibernated")
      return {
        ...view,
        presence: "hibernated",
        ...(view.kind === "agent" && row.wake && HOOK_WAKE.test(row.wake) ? { wake: row.wake as Wake } : {}),
        ...(waking !== null && waking !== undefined && waking > this.now() ? { waking: true as const } : {}),
      }
    return remote && row.connections > 0 && (mirrored === "online" || mirrored === "idle") ? { ...view, presence: mirrored } : view
  }

  protected override shownPresenceOf(row: EndpointRow, now: number): Presence {
    const { remote, mirrored_presence: mirrored } = row as FederatedRow
    if (remote && mirrored === "hibernated") return "hibernated"
    return remote && row.connections > 0 && (mirrored === "online" || mirrored === "idle") ? mirrored : super.shownPresenceOf(row, now)
  }

  /** another machine's rows are active by what it mirrors, and any row by activity seen here in memory */
  protected override activeSql(since: number): { sql: string; params: SqlValue[] } {
    const base = super.activeSql(since)
    const seen = [...this.observed].flatMap(([id, at]) => (at >= since ? [id] : []))
    return {
      sql: `(remote IS NOT NULL OR ${base.sql}${seen.length ? ` OR id IN (SELECT value FROM json_each(?))` : ""})`,
      params: [...base.params, ...(seen.length ? [JSON.stringify(seen)] : [])],
    }
  }

  protected override recentAlso(): string {
    return "(remote IS NOT NULL AND mirrored_presence = 'hibernated')"
  }

  protected override hibernated(row: EndpointRow): boolean {
    return super.hibernated(row) || ((row as FederatedRow).remote !== null && (row as FederatedRow).mirrored_presence === "hibernated")
  }

  protected override address(row: EndpointRow): string {
    const remote = (row as FederatedRow).remote
    if (remote && isForeign(remote)) return remote.slice(1)
    return remote ? this.remoteAddress(remote) : super.address(row)
  }

  protected override subject(row: EndpointRow): PolicySubject {
    const remote = (row as FederatedRow).remote
    if (!remote) return super.subject(row)
    return {
      handle: "",
      harness: row.harness,
      kind: row.kind,
      labels: JSON.parse(row.labels) as Record<string, string>,
      ...(isForeign(remote) ? { account: foreignOf(remote) } : {}),
    }
  }

  /** a stand-in for another account's sender is no endpoint of this relay: list, peers and snapshots leave it out */
  protected override listable(row: EndpointRow): boolean {
    const remote = (row as FederatedRow).remote
    return !remote || !isForeign(remote)
  }

  /** an address of another account (a sender's stand-in, or a target with none) is checked as that account's endpoint */
  protected override policySubject(address: string): PolicySubject {
    const proxy = typeof address === "string" ? this.byRemote(`@${address.trim()}`) : undefined
    if (proxy) return this.subject(proxy)
    const foreign = this.foreignAccount(address)
    if (foreign) return foreignNode(foreign).subject
    return super.policySubject(address)
  }

  /**
   * another machine's row sits in no local tree: a fleet of its own on its machine, so a scoped local endpoint reaches it only by a leaving
   * selector; its mirrored ancestors are kept so a cap widened by one of them is clipped as on its machine
   */
  protected override scopeSubject(row: EndpointRow): ScopeSubject {
    const remote = (row as FederatedRow).remote
    if (!remote) return super.scopeSubject(row)
    const ancestors: string[] = []
    for (let id = row.parent_ep; id && id !== row.id && !ancestors.includes(id) && ancestors.length <= LIMITS.depthMax; id = this.byId(id)?.parent_ep ?? null)
      ancestors.push(id)
    return {
      id: row.id,
      tree: row.tree ?? row.id,
      ancestors,
      groups: [],
      rootHandle: "",
      machine: machinePart(remote),
      local: false,
      ...(row.kind === "agent" && !this.placedRoot(row) ? { root: false } : {}),
    }
  }

  /** another machine's row has the rules and caps its machine mirrored; only the hub's own human (a full login on the hub) is the account's human */
  protected override scopeNode(row: EndpointRow): ScopeNode {
    const remote = (row as FederatedRow).remote
    if (!remote) return super.scopeNode(row)
    if (isForeign(remote))
      return { id: row.id, address: this.address(row), subject: this.subject(row), rules: {}, caps: { caps: [], allow: {} }, groups: [], policy: [] }
    const subject = row.kind === "system" ? this.subject(row) : { ...this.subject(row), scope: this.scopeSubject(row) }
    const human = row.kind === "human" && handlePart(remote) === "" && this.isLocalUser(machinePart(remote))
    const caps = row.caps ? (JSON.parse(row.caps) as ScopeCaps) : { caps: [], allow: {} }
    return {
      id: row.id,
      address: this.address(row),
      subject,
      human,
      rules: row.rules ? (JSON.parse(row.rules) as ScopeRules) : {},
      caps: { caps: caps.caps, allow: caps.allow ?? {} },
      groups: [],
      policy: [],
    }
  }

  /**
   * throws not_found, as send() does, when the scope refuses a local endpoint's message to an address on another machine, a reply
   * (`replyTo`, its parent) to a message it got from that address passing as a solicited one; to another account, the cross-account rule on
   * the sender's out lists, unless it replies to a message it got from exactly that address
   */
  scopeCheck(from: string, to: unknown, replyTo?: string): void {
    const foreign = this.foreignAccount(to)
    if (!foreign) {
      const parent = replyTo === undefined ? undefined : one<MessageRow>(this.sql, `SELECT * FROM messages WHERE id = ?`, String(replyTo))
      this.checkScope(this.mustEndpoint(from), this.resolve(to), String(to).trim(), parent)
      return
    }
    const sender = this.mustEndpoint(from)
    const text = String(to).trim()
    if (replyTo !== undefined) {
      const parent = one<{ from_ep: string }>(
        this.sql,
        `SELECT m.from_ep AS from_ep FROM messages m JOIN deliveries d ON d.message_id = m.id WHERE m.id = ? AND d.endpoint = ?`,
        replyTo,
        from,
      )
      const origin = parent ? this.byId(parent.from_ep) : undefined
      if (origin && this.address(origin) === text) return
    }
    const admission = this.crossAdmission(from, "out", foreignNode(foreign))
    if (admission.ok) return
    this.audit("scope_refused", from, null, { from: this.address(sender), to: text, dir: "out", reason: admission.why })
    throw new RelayError("not_found", `no endpoint ${text}`)
  }

  /** whether direction `dir` of `endpoint` admits an endpoint of another account: only an `acct:` selector in each list, or no list at all */
  crossAdmission(endpoint: string, dir: ScopeDirection, peer: ScopeNode | { account: string; machine: string; handle: string }): Admission {
    const world = this.scopeWorld()
    const node = world.node(endpoint)
    if (!node) return { ok: false, why: "the endpoint is gone" }
    return admits(world, node, dir, "id" in peer ? peer : foreignNode(peer))
  }

  protected override envelope(row: MessageRow, seq?: number, recipient?: string): Envelope {
    const envelope = super.envelope(row, seq, recipient)
    const sender = this.byId(row.from_ep) as FederatedRow | undefined
    if (sender?.remote && isForeign(sender.remote)) {
      const account = foreignOf(sender.remote)
      const parts = sender.remote.slice(1).split("/")
      const { rel: _, ...from } = envelope.from
      envelope.from = {
        ...from,
        user: account,
        auth: "contact",
        account,
        rel: `contact:${account}`,
        ...(parts.length === 3 ? { machine: parts[1]! } : {}),
        ...(sender.kind === "human" ? { human: true as const } : {}),
      }
      return envelope
    }
    const machine = sender?.remote ? machinePart(sender.remote) : null
    const other = machine !== null && !this.isLocalUser(machine)
    const human = other && sender?.kind === "human" && row.sender_tty === 1
    envelope.from = { ...envelope.from, auth: sender?.auth ?? this.defaultAuth, ...(other ? { machine } : {}), ...(human ? { human: true as const } : {}) }
    return envelope
  }

  // mirrored and claimed rows

  /**
   * upserts a machine's endpoints from its views, never over a direct client's claimed row; `full` marks its mirrored rows missing from the
   * list offline. An agent's place is worked out here from its mirrored parent, and a cap seen once stays until the endpoint is released
   * (a new `incarnation`). A row is written only when something in it changed. `seen` gathers the remotes of a full mirror sent in several
   * frames: each frame adds its own, and the closing `full` one counts every remote in it as listed.
   */
  /** {@link applyMirror}, then on a hub with topics the subscriptions a change of placement, rules or caps ended are dropped */
  mirror(machine: string, views: unknown, options: MirrorOptions = {}): MirrorChange[] {
    const changes = this.applyMirror(machine, views, options)
    if (this.topicMachines && changes.length) this.pruneTopics()
    return changes
  }

  private applyMirror(machine: string, views: unknown, options: MirrorOptions = {}): MirrorChange[] {
    this.checkMachine(machine)
    if (!Array.isArray(views)) throw new RelayError("invalid_params", "endpoints must be a list")
    if (this.endpointCap !== null && views.length > this.endpointCap)
      throw new RelayError(
        "too_large",
        `at most ${this.endpointCap} endpoints on this relay, and this mirror carries ${views.length}; the deployment raises the endpoints key of SCP_LIMITS`,
      )
    const most = options.views ?? (this.endpointCap === null ? PART_VIEWS : Infinity)
    if (views.length > most) throw new RelayError("too_large", `at most ${most} endpoints`)
    const all = views.map((view) => this.parseView(view, !!options.chatSources))
    const parsed = [...new Map(all.map((view) => [view.handle, view])).values()]
    if (options.syncEndpoints !== undefined) {
      const seen = options.seen ?? new Set<string>()
      const listed = seen.size + parsed.filter((view) => !seen.has(`${machine}/${view.handle}`)).length
      if (listed > options.syncEndpoints) throw new RelayError("too_large", "mirror sync has too many endpoints")
    }
    const auth = options.auth ?? null
    return this.tx(() => {
      const now = this.now()
      const changes: MirrorChange[] = []
      const seen = options.seen ?? new Set<string>()
      const batch: { view: ParsedView; id: string; before: FederatedRow | undefined }[] = []
      const renamed = new Map<string, string>()
      const affected = new Set<string>()
      const replaced: string[] = []
      let previous: string[] = []
      this.applying = this.applyingRows(machine, parsed)
      try {
        const added = parsed.filter(
          (view) => !this.byRemote(`${machine}/${view.handle}`) && (view.was === null || this.byRemote(`${machine}/${view.was}`)?.token_hash !== null),
        ).length
        if (added) this.checkCap(added)
        const renames = this.renames(machine, parsed)
        const leaving = new Set([...renames.values()].map((row) => row.remote))
        const beforeMove = (view: ParsedView) => {
          const remote = `${machine}/${view.handle}`
          return renames.get(view.handle) ?? (leaving.has(remote) ? undefined : this.byRemote(remote))
        }
        if (options.chatSources) {
          for (const view of all) {
            if (!view.chatSource || view.scope.incarnation !== undefined) continue
            const before = beforeMove(view)
            if (!before?.incarnation || before.incarnation.indexOf(".") < 1) throw new RelayError("invalid_params", "missing chat source holder")
          }
        }
        const moves = [...renames].map(([handle, row]) => ({ row, to: `${machine}/${handle}`, children: this.childrenOf(row.remote!) }))
        for (const { row, children } of moves) {
          affected.add(row.id)
          for (const child of children) affected.add(child)
        }
        if (this.objHub) {
          const ids = parsed.flatMap((view) => {
            const row = beforeMove(view)
            return row && auth && row.auth !== auth && row.token_hash === null && row.kind === "agent" ? [row.id] : []
          })
          previous = this.changing(ids)
          if (auth === "account+bridge") this.dropObjectiveMail(ids, "adoption", machine)
          else this.dropObjectiveMail(ids, "reclaim")
          if (affected.size) previous.push(...this.objDescendants([...affected]))
        }
        for (const { row } of moves) this.sql.all(`UPDATE endpoints SET remote = NULL WHERE id = ?`, row.id)
        for (const { row, to, children } of moves) {
          this.sql.all(`UPDATE endpoints SET remote = ? WHERE id = ?`, to, row.id)
          this.sql.all(`UPDATE endpoints SET parent_addr = ? WHERE id IN (SELECT value FROM json_each(?))`, to, JSON.stringify(children))
          renamed.set(row.id, row.remote!.slice(machine.length + 1))
        }
        if (moves.length) this.applying = this.applyingRows(machine, parsed)
        const targets = new Set(moves.map(({ to }) => to))
        const followed = new Map(moves.filter(({ row }) => !targets.has(row.remote!)).map(({ row, to }) => [row.remote!, to]))
        for (const view of parsed) {
          const remote = `${machine}/${view.handle}`
          seen.add(remote)
          const before = this.byRemote(remote)
          if (before && before.token_hash !== null) continue
          if (!before) this.checkCap()
          const id = before?.id ?? this.insertRemote(remote, view.kind, view.harness, auth, now)
          if (!before) this.applied(super.byId(id) as FederatedRow)
          batch.push({ view, id, before })
        }
        const place = this.placer(machine, batch)
        for (const { view, id, before } of batch) {
          const row = before ?? (this.byId(id) as FederatedRow)
          if (before && view.kind === "agent" && this.dropEarlierHolder(before, view.scope.incarnation)) replaced.push(id)
          const live = view.presence !== "offline" && view.presence !== "hibernated"
          const next: Partial<FederatedRow> = {
            kind: view.kind,
            harness: view.harness,
            model: view.model,
            cwd: view.cwd,
            labels: view.labels,
            status_state: view.status?.state ?? null,
            status_note: view.status?.note ?? null,
            token_hash: null,
            connections: live ? 1 : 0,
            mirrored_presence: view.presence,
            waking_until: view.presence === "hibernated" ? row.waking_until : null,
            last_seen: view.lastSeen ?? (live ? now : (before?.last_seen ?? null)),
            mirrored_active: view.activeAt,
            auth: auth ?? row.auth,
            ...(view.kind === "agent" ? this.scopeColumns(machine, this.followLink(view.scope, followed), row, place(view.handle)) : {}),
          }
          const columns = Object.entries(next).filter(([column, value]) => row[column as keyof FederatedRow] !== value)
          if (
            this.objHub &&
            view.kind === "agent" &&
            (!before || columns.some(([k]) => ["auth", "incarnation", "parent_ep", "parent_addr", "depth", "tree", "obj_controller", "labels"].includes(k)))
          )
            affected.add(id)
          if (options.chatSources) {
            if (view.chatSource === undefined) this.sql.all(`DELETE FROM hub_chat_sources WHERE endpoint = ?`, id)
            else
              this.sql.all(
                `INSERT INTO hub_chat_sources (endpoint, machine, binding, link, remote, incarnation, report)
               VALUES (?, ?, ?, ?, ?, ?, ?)
               ON CONFLICT(endpoint) DO UPDATE SET binding = excluded.binding, link = excluded.link, remote = excluded.remote,
                 incarnation = excluded.incarnation, report = excluded.report
               WHERE binding != excluded.binding OR link != excluded.link OR remote != excluded.remote
                 OR incarnation IS NOT excluded.incarnation OR report != excluded.report`,
                id,
                machine,
                options.chatSources.binding,
                options.chatSources.link,
                `${machine}/${view.handle}`,
                next.incarnation ?? null,
                JSON.stringify(view.chatSource),
              )
          }
          const was = renamed.get(id)
          if (!columns.length && was === undefined) continue
          if (columns.length) {
            this.sql.all(
              `UPDATE endpoints SET ${columns.map(([column]) => `${column} = ?`).join(", ")} WHERE id = ?`,
              ...columns.map(([, value]) => value as SqlValue),
              id,
            )
            this.applied({ ...(this.applying?.byId.get(id) ?? row), ...Object.fromEntries(columns) })
          }
          const change = this.diff(before, this.byId(id)!)
          if (was !== undefined) changes.push({ ...(change ?? { view: this.remoteView(this.byId(id)!), added: false, presence: true, status: false }), was })
          else if (change) changes.push(change)
        }
        if (options.full) {
          if (options.chatSources) {
            const reports = this.sql.all<{ endpoint: string; remote: string }>(`SELECT endpoint, remote FROM hub_chat_sources WHERE machine = ?`, machine)
            for (const report of reports) if (!seen.has(report.remote)) this.sql.all(`DELETE FROM hub_chat_sources WHERE endpoint = ?`, report.endpoint)
          }
          const missing = this.sql
            .all<FederatedRow>(
              `SELECT * FROM endpoints INDEXED BY endpoints_remote WHERE remote >= ? AND remote < ? AND token_hash IS NULL
               AND (connections > 0 OR mirrored_presence = 'hibernated' OR wake IS NOT NULL)`,
              ...prefixRange(`${machine}/`),
            )
            .filter((row) => !seen.has(row.remote!))
          for (const row of missing) this.applied(this.applying?.byId.get(row.id) ?? row)
          for (const row of missing) {
            const hibernated = row.mirrored_presence === "hibernated"
            const presence = hibernated || row.connections > 0
            const wake = row.wake && HOOK_WAKE.test(row.wake) ? row.wake : null
            if (!presence && wake === row.wake) continue
            const after = {
              ...row,
              connections: 0,
              wake,
              last_seen: !hibernated && row.connections > 0 ? now : row.last_seen,
              ...(hibernated ? { mirrored_presence: "offline" as const, waking_until: null } : {}),
            }
            this.sql.all(
              `UPDATE endpoints SET connections = 0, wake = ?, last_seen = ?, mirrored_presence = ?, waking_until = ? WHERE id = ?`,
              wake,
              after.last_seen,
              after.mirrored_presence,
              after.waking_until,
              row.id,
            )
            this.applied(after)
            changes.push({ view: this.remoteView(after), added: false, presence, status: false })
          }
        }
      } finally {
        this.applying = null
      }
      if (this.objHub && affected.size) {
        if (replaced.length) this.invalidateRoots(replaced)
        this.changed([...affected], previous)
      }
      return changes
    })
  }

  /** whether this broker keeps inactive agents past the wakeable day */
  get extendedHistory(): boolean {
    return this.historicAfterS > LIMITS.listOfflineWithinS
  }

  /** local rows in the mirror window, live rows and those the link may still need to retire */
  mirrorCandidates(known?: ReadonlySet<string>, dayOnly = false): EndpointView[] {
    const now = this.now()
    this.endExited(now)
    const seconds = dayOnly ? LIMITS.listOfflineWithinS : Math.max(LIMITS.listOfflineWithinS, this.historicAfterS)
    const active = Number.isFinite(seconds) ? this.activeSql(now - seconds * 1000) : undefined
    return this.pass(() => {
      const rows = this.sql.all<EndpointRow>(
        `SELECT * FROM endpoints WHERE remote IS NULL AND kind != 'system' AND substr(handle, 1, ${GONE_PREFIX.length}) != '${GONE_PREFIX}'
         AND (kind = 'human' OR connections > 0 OR wakers > 0 OR waker_left >= ? OR substr(session, 1, 4) = 'sub:'
              OR ${active?.sql ?? "1"} OR handle IN (SELECT value FROM json_each(?)))
         ORDER BY kind DESC, handle`,
        now - LIMITS.restartGraceS * 1000,
        ...(active?.params ?? []),
        JSON.stringify(active && known ? [...known] : []),
      )
      this.known(rows)
      return rows.map((row) => this.view(row))
    })
  }

  /**
   * a local agent's place, rules and caps as its machine's bridge mirrors them (MirrorScope), with its title; nothing for another row. Caps
   * looser than the ones mirrored last move the endpoint's scope epoch and so its incarnation: a hub keeps the caps it has seen until that changes
   */
  mirrorScope(endpoint: string): MirrorScope & { title?: string | null } {
    const row = this.mustEndpoint(endpoint)
    if (row.kind !== "agent" || !this.localRow(row)) return {}
    const node = this.scopeNode(row)
    const root = row.tree ? this.byId(row.tree) : row
    const parent = row.parent_ep ? this.byId(row.parent_ep) : undefined
    const caps: ScopeCap[] = [...node.caps.caps]
    for (const group of node.groups) {
      for (const dir of ["in", "out"] as const) {
        const rules = group[dir]
        if (!rules) continue
        const list = { source: "", by: group.owner, group: group.name, entries: [] }
        const sels = [...rules, ...(node.caps.allow[groupCapKey(group.name, dir)] ?? [])].map((entry) => ({ ...entry, sel: effectiveSelector(list, entry) }))
        caps.push({ id: groupCapKey(group.name, dir), dir, by: group.owner, sels })
      }
    }
    for (const cap of node.policy) caps.push({ id: `policy:${cap.match}:${cap.dir}`, dir: cap.dir, by: "policy", sels: cap.sels })
    const allow = Object.fromEntries(Object.entries(node.caps.allow).filter(([key]) => key.startsWith("inherited:")))
    const rules: MirrorRules = { ...(node.rules.in ? { in: node.rules.in } : {}), ...(node.rules.out ? { out: node.rules.out } : {}) }
    const wire = caps.length || Object.keys(allow).length ? this.wireCaps({ caps, allow }) : null
    const epoch = this.scopeEpoch(row as FederatedRow, wire)
    return {
      tree: root?.handle ?? null,
      parent_ep: parent?.handle ?? null,
      depth: row.depth ?? 0,
      parent_addr: row.parent_addr ?? null,
      rules: Object.keys(rules).length ? rules : null,
      caps: wire,
      title: row.title ?? null,
      incarnation: `${this.mirrorHolder(row)}.${epoch}`,
    }
  }

  private scopeEpoch(row: FederatedRow, caps: MirrorCaps | null): number {
    const epoch = row.scope_epoch ?? 0
    const text = caps ? JSON.stringify(caps) : null
    if (text === row.mirrored_caps) return epoch
    const seen = row.mirrored_caps ? (JSON.parse(row.mirrored_caps) as MirrorCaps) : null
    const next = seen && loosens(seen, caps ?? { caps: [] }) ? epoch + 1 : epoch
    this.sql.all(`UPDATE endpoints SET scope_epoch = ?, mirrored_caps = ? WHERE id = ?`, next || null, text, row.id)
    return next
  }

  /**
   * a direct client's claim of `<machine>/<handle>`, with claim()'s takeover and suffix rules, and its `exact`, `scope`, `allow`, `in` and
   * `out`: a new row takes the claim's own rules, a taken-over one keeps its own. An exact claim is never suffixed: it joins a live claimed
   * row of the same harness no process or session holds, with no new token, and is refused as claim() refuses one otherwise
   */
  claimOn(machine: string, claim: Claim, auth: RelayAuth = "account"): { endpoint: EndpointView; token?: string } {
    this.checkMachine(machine)
    const harness = cleanText(claim.harness, "harness", 32) ?? "cli"
    if (!validHarness(harness)) throw new RelayError("invalid_params", `harness ${JSON.stringify(harness)} is not a valid name`)
    const wanted = cleanText(claim.handle, "handle", 63) ?? harness
    if (!validHandle(wanted)) throw new RelayError("invalid_params", `handle ${JSON.stringify(wanted)} is not valid: lowercase letters, digits, . _ -`)
    const fields = {
      model: cleanText(claim.model, "model", 128),
      cwd: cleanText(claim.cwd, "cwd", 1024),
      parent: cleanText(claim.parent, "parent", 128),
      labels: JSON.stringify(cleanLabels(claim.labels)),
    }
    const leaked = [wanted, fields.model, fields.cwd, fields.parent, fields.labels].map((v) => (v ? findSecret(v) : null)).find(Boolean)
    if (leaked) throw new RelayError("secret_refused", `the claim looks like it carries a credential (${leaked})`)
    const rules = this.claimRules(claim)
    const exact = claim.exact === true
    return this.tx(() => {
      const now = this.now()
      let row: FederatedRow | undefined
      let created = false
      let joined = false
      for (let n = 1; n < (exact ? 2 : 1000) && !row; n++) {
        const handle = n === 1 ? wanted : `${wanted.slice(0, 58)}-${n}`
        const held = this.byRemote(`${machine}/${handle}`)
        if (!held) {
          this.checkCap()
          row = this.byId(this.insertRemote(`${machine}/${handle}`, "agent", harness, auth, now)) as FederatedRow
          created = true
        } else if (held.kind === "agent" && held.connections === 0 && harnessFits(held.harness, harness)) {
          row = held
        } else if (
          exact &&
          held.kind === "agent" &&
          held.token_hash !== null &&
          held.process === null &&
          held.session === null &&
          held.parent_ep === null &&
          harnessFits(held.harness, harness)
        ) {
          row = held
          joined = true
        } else if (held.kind === "agent" && held.connections === 0 && (held.last_seen ?? held.created_at) < now - LIMITS.handleBoundS * 1000) {
          this.retire(held.id)
          n--
        }
      }
      if (!row) {
        if (exact) throw this.exactRefusal(this.byRemote(`${machine}/${wanted}`)!, wanted, harness, now)
        throw new RelayError("invalid_params", `no free handle for ${wanted} on ${machine}`)
      }
      if (created) {
        const own = this.boundRules(rules)
        if (Object.keys(own).length) this.sql.all(`UPDATE endpoints SET rules = ? WHERE id = ?`, JSON.stringify(own), row.id)
        for (const dir of ["in", "out"] as const) this.needGroups(this.byId(row.id)!, rules[dir])
      }
      const prior = this.changing([row.id])
      if (this.objHub) {
        const owner = this.binder(machine)
        if (!created && !joined) {
          this.invalidateRoots([row.id])
          this.dropObjectiveMail([row.id], "reclaim", machine)
        }
        this.sql.all(
          "UPDATE endpoints SET obj_controller = ?, depth = CASE WHEN ? THEN 0 ELSE depth END WHERE id = ?",
          owner,
          created && !fields.parent ? 1 : 0,
          row.id,
        )
      }
      const token = joined ? undefined : `kre_${randomHex(32)}`
      this.sql.all(
        `UPDATE endpoints SET harness = ?, model = ?, cwd = ?, parent = ?, labels = ?, token_hash = ${token ? "?" : "token_hash"}, auth = ?, connections = connections + 1, last_seen = ? WHERE id = ?`,
        keptHarness(row.harness, harness),
        fields.model,
        fields.cwd,
        fields.parent,
        fields.labels,
        ...(token ? [this.hash(token)] : []),
        auth,
        now,
        row.id,
      )
      this.changed([row.id], prior)
      this.audit("claim", row.id, null, { handle: row.remote, harness, ...(joined ? { joined: true } : {}) })
      return { endpoint: this.view(this.byId(row.id)!), ...(token ? { token } : {}) }
    })
  }

  leaveOn(endpoint: string): EndpointView {
    const row = this.mustEndpoint(endpoint) as FederatedRow
    if (!row.remote || !row.token_hash) throw new RelayError("invalid_params", "only a direct client endpoint can leave")
    if (row.parent_ep !== null && row.linked === null) throw new RelayError("scope_refused", "a spawned worker stays joined while it runs")
    return this.tx(() => {
      const prior = this.changing([endpoint])
      this.sql.all(
        `UPDATE endpoints SET session = NULL, token_hash = NULL, depth = CASE WHEN parent_ep IS NULL THEN COALESCE(depth, 0) ELSE depth END, hook_seen = NULL, hook_ended = ?, wake = NULL, hold_ref = NULL WHERE id = ?`,
        this.now(),
        endpoint,
      )
      this.record("leave", endpoint, null, { handle: row.handle })
      this.changed([endpoint], prior)
      return this.whoami(endpoint)
    })
  }

  /**
   * resume() for a direct client of `machine`, its labels replaced by what `relabel` makes of them, held to the label limits: a token of
   * another machine's endpoint is refused
   */
  resumeOn(machine: string, token: string, relabel?: (labels: Record<string, string>) => unknown): EndpointView {
    const row = typeof token === "string" ? one<FederatedRow>(this.sql, `SELECT * FROM endpoints WHERE token_hash = ?`, this.hash(token)) : undefined
    if (!row?.remote || machinePart(row.remote) !== machine) throw new RelayError("unauthorized", "unknown resume token")
    if (this.objHub && row.obj_controller && row.obj_controller !== this.binder(machine)) throw new RelayError("unauthorized", "the claiming member changed")
    if (!relabel && (!this.objHub || row.obj_controller)) return this.resume(token)
    const merged = relabel ? JSON.stringify(cleanLabels(relabel(JSON.parse(row.labels) as Record<string, string>))) : row.labels
    return this.tx(() => {
      const prior = this.changing([row.id])
      if (this.objHub && !row.obj_controller) this.sql.all("UPDATE endpoints SET obj_controller = ? WHERE id = ?", this.binder(machine), row.id)
      if (merged !== row.labels) this.sql.all(`UPDATE endpoints SET labels = ? WHERE id = ?`, merged, row.id)
      const endpoint = this.resume(token)
      this.changed([row.id], prior)
      return endpoint
    })
  }

  /** every live row of other machines (or of one machine), as views with their machine; with `reachable`, not the ones no peer can reach unless `keep` names one or a kept row sits under it */
  remoteViews(filter: { except?: string; machine?: string; reachable?: boolean; keep?: Set<string> } = {}): RemoteView[] {
    return this.pass(() => this.remoteViewsNow(filter))
  }

  private remoteViewsNow(filter: Parameters<FederatedCore["remoteViews"]>[0] & {}): RemoteView[] {
    const now = this.now()
    const rows =
      filter.machine === undefined
        ? this.sql.all<FederatedRow>(`SELECT * FROM endpoints WHERE remote IS NOT NULL ORDER BY remote`)
        : this.sql.all<FederatedRow>(`SELECT * FROM endpoints WHERE remote >= ? AND remote < ? ORDER BY remote`, ...prefixRange(`${filter.machine}/`))
    this.known(rows)
    const listed = rows.filter(
      (row) => (!filter.except || machinePart(row.remote!) !== filter.except) && (!filter.machine || machinePart(row.remote!) === filter.machine),
    )
    if (!filter.reachable) return listed.map((row) => this.remoteView(row))
    const byId = new Map(listed.map((row) => [row.id, row]))
    const kept = new Set<string>()
    for (const row of listed) {
      if (this.unreachable(row, now) && !filter.keep?.has(row.id)) continue
      for (let at: FederatedRow | undefined = row; at && !kept.has(at.id); at = at.parent_ep ? byId.get(at.parent_ep) : undefined) kept.add(at.id)
    }
    return listed.filter((row) => kept.has(row.id)).map((row) => this.remoteView(row))
  }

  /** a mirrored agent its machine no longer shows reachable: historic, offline, not hibernated and with no wake, as a full mirror leaves one out */
  private unreachable(row: FederatedRow, now: number): boolean {
    return (
      row.kind === "agent" &&
      row.token_hash === null &&
      row.connections === 0 &&
      row.mirrored_presence !== "hibernated" &&
      (row.wake === null || row.wake === undefined || row.wake === "none" || HOOK_WAKE.test(row.wake)) &&
      this.historic(row, now)
    )
  }

  remoteRowsOf(machine: string): RemoteView[] {
    return this.remoteViews({ machine })
  }

  /** the row `endpoint` as {@link remoteRowsOf} shows it among `machine`'s rows, or null */
  remoteRowOf(machine: string, endpoint: string): RemoteView | null {
    return this.pass(() => {
      const row = this.byId(endpoint) as FederatedRow | undefined
      return row?.remote && machinePart(row.remote) === machine ? this.remoteView(row) : null
    })
  }

  /** a bridge went away: its mirrored rows show offline */
  /** shows the mirrored hibernated row `id` waking until `until`; false when the row is not, or no longer, mirrored hibernated */
  markWaking(id: string, until: number): boolean {
    return (
      this.sql.all(
        `UPDATE endpoints SET waking_until = ? WHERE id = ? AND remote IS NOT NULL AND token_hash IS NULL AND mirrored_presence = 'hibernated' RETURNING id`,
        until,
        id,
      ).length > 0
    )
  }

  /** ends the waking of rows that timed out by `now` (with `machine`, of that machine's rows at any time); the mirrored hibernated ones it ended */
  endWaking(now: number, machine?: string): RemoteView[] {
    const rows =
      machine === undefined
        ? this.sql.all<{ id: string }>(`UPDATE endpoints SET waking_until = NULL WHERE waking_until <= ? RETURNING id`, now)
        : this.sql.all<{ id: string }>(
            `UPDATE endpoints SET waking_until = NULL WHERE waking_until IS NOT NULL AND remote >= ? AND remote < ? RETURNING id`,
            ...prefixRange(`${machine}/`),
          )
    return rows.flatMap((row) => {
      const found = this.byId(row.id) as FederatedRow | undefined
      return found?.remote && found.token_hash === null && found.mirrored_presence === "hibernated" ? [this.remoteView(found)] : []
    })
  }

  /** when the next mirrored hibernated row's waking times out, or null */
  wakingDue(): number | null {
    return (
      one<{ at: number | null }>(
        this.sql,
        `SELECT MIN(waking_until) AS at FROM endpoints INDEXED BY endpoints_waking
         WHERE waking_until IS NOT NULL AND remote IS NOT NULL AND token_hash IS NULL AND mirrored_presence = 'hibernated'`,
      )?.at ?? null
    )
  }

  markOffline(machine: string): MirrorChange[] {
    const rows = this.sql.all<{ id: string }>(
      `UPDATE endpoints INDEXED BY endpoints_remote SET connections = 0, last_seen = ? WHERE remote >= ? AND remote < ? AND token_hash IS NULL AND connections > 0 RETURNING id`,
      this.now(),
      ...prefixRange(`${machine}/`),
    )
    return rows.map((row) => ({ view: this.remoteView(this.byId(row.id)!), added: false, presence: true, status: false }))
  }

  /**
   * a released machine: its rows are retired like a gone handle and can't be resolved or resumed again; with `queue`,
   * their unread deliveries go too, and each message they leave delivered to no one, unless it is a request or has
   * replies, which askers still look up
   */
  dropMachine(machine: string, options: { queue?: boolean } = {}): number {
    const ids = this.objHub
      ? this.sql.all<{ id: string }>("SELECT id FROM endpoints WHERE remote >= ? AND remote < ?", ...prefixRange(`${machine}/`)).map((r) => r.id)
      : []
    const before = this.changing(ids)
    for (const id of ids) this.rememberController(id)
    const rows = this.sql.all<{ id: string; kind: string }>(
      `UPDATE endpoints SET handle = ? || id, remote = NULL, token_hash = NULL, connections = 0 WHERE remote >= ? AND remote < ? RETURNING id, kind`,
      GONE_PREFIX,
      ...prefixRange(`${machine}/`),
    )
    this.changed(ids, before)
    for (const row of rows) if (row.kind === "agent") this.objReleaseLane(row.id)
    if (options.queue && this.xinbox) {
      this.xfloor()
      this.sql.all(`DELETE FROM xinbox WHERE endpoint IN (SELECT value FROM json_each(?))`, JSON.stringify(rows.map((row) => row.id)))
    }
    if (options.queue) {
      for (const { id } of rows) {
        for (const { message_id } of this.sql.all<{ message_id: string }>(
          `DELETE FROM deliveries WHERE endpoint = ? AND acked_at IS NULL RETURNING message_id`,
          id,
        )) {
          this.sql.all(
            `DELETE FROM messages WHERE id = ? AND kind != 'request' AND NOT EXISTS (SELECT 1 FROM deliveries WHERE message_id = ?) AND NOT EXISTS (SELECT 1 FROM messages WHERE reply_to = ?)
             AND NOT EXISTS (SELECT 1 FROM topic_retained WHERE message_id = ?)`,
            message_id,
            message_id,
            message_id,
            message_id,
          )
        }
      }
    }
    return rows.length
  }

  /**
   * hands a machine's direct-client rows with no connection (or only `endpoint`) to its bridge, as the roots they were: their resume tokens are
   * dropped, so the bridge mirrors them, and their unread deliveries get fresh seqs past any bridge's replay cursor;
   * returns those deliveries
   */
  adoptClaimed(machine: string, endpoint?: string): { seq: number; endpoint: string }[] {
    return this.tx(() => {
      const now = this.now()
      const ids = this.objHub
        ? this.sql
            .all<{ id: string }>(
              `SELECT id FROM endpoints WHERE remote >= ? AND remote < ? AND token_hash IS NOT NULL AND connections = 0 ${endpoint ? "AND id = ?" : ""}`,
              ...[...prefixRange(`${machine}/`), ...(endpoint ? [endpoint] : [])],
            )
            .map((r) => r.id)
        : []
      const prior = this.changing(ids)
      this.dropObjectiveMail(ids, "adoption", machine)
      const rows = this.sql.all<{ id: string }>(
        `UPDATE endpoints SET token_hash = NULL, depth = CASE WHEN parent_ep IS NULL THEN COALESCE(depth, 0) ELSE depth END
         WHERE remote >= ? AND remote < ? AND token_hash IS NOT NULL AND connections = 0 ${endpoint ? "AND id = ?" : ""} RETURNING id`,
        ...[...prefixRange(`${machine}/`), ...(endpoint ? [endpoint] : [])],
      )
      this.changed(ids, prior)
      const adopted: { seq: number; endpoint: string }[] = []
      for (const { id } of rows) {
        const unread = this.sql.all<{ seq: number; message_id: string; expires_at: number }>(
          `DELETE FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ? RETURNING seq, message_id, expires_at`,
          id,
          now,
        )
        for (const row of unread.sort((a, b) => a.seq - b.seq)) {
          const seq = this.insertDelivery(row.message_id, id, row.expires_at)
          adopted.push({ seq, endpoint: id })
        }
      }
      return adopted
    })
  }

  // hops

  /** the hop a message from this endpoint would get from what it received lately, at most {@link HOP_FLOOR_MAX} as a forward carries it */
  causalHop(endpoint: string): number {
    const row = this.mustEndpoint(endpoint)
    return row.last_received_at !== null && row.last_received_at >= this.now() - LIMITS.causalWindowS * 1000
      ? Math.min((row.last_received_hop ?? 0) + 1, HOP_FLOOR_MAX)
      : 0
  }

  /** records that an endpoint received a message of `hop`, as reading its inbox does */
  markReceived(endpoint: string, hop: number): void {
    const now = this.now()
    this.sql.all(
      `UPDATE endpoints SET last_received_at = ?, last_received_hop = MAX(?, CASE WHEN last_received_at >= ? THEN COALESCE(last_received_hop, 0) ELSE 0 END) WHERE id = ?`,
      now,
      hop,
      now - LIMITS.causalWindowS * 1000,
      endpoint,
    )
  }

  // messages across machines

  /**
   * why the local policy refuses a hub delivery to the local `endpoint`, or null; checks the message as admit() does and creates its sender's
   * proxy row; relay notices always pass. A scope refusal throws not_found, as send() does; a redelivery of an admitted message skips it.
   */
  inboundRefusal(endpoint: string, message: Envelope): string | null {
    const recipient = this.mustEndpoint(endpoint)
    this.checkEnvelope(message)
    const sender = this.byId(this.tx(() => this.proxyFor(message.from, message.via !== undefined)))!
    if (sender.kind === "system") return null
    if (!one(this.sql, `SELECT 1 FROM deliveries WHERE message_id = ? AND endpoint = ?`, message.id, endpoint)) {
      const parent =
        message.kind === "reply" && message.reply_to ? one<MessageRow>(this.sql, `SELECT * FROM messages WHERE id = ?`, message.reply_to) : undefined
      const remote = (sender as FederatedRow).remote
      const unverified = sender.kind === "human" && !remote && message.from.claims.tty === false
      if (remote && isForeign(remote)) this.checkForeignIn(sender, recipient, parent)
      else if (!objStatus(message)) this.checkScope(sender, recipient, this.address(recipient), parent, unverified)
    }
    return this.checkPolicy(this.addressOf(sender.id), this.addressOf(endpoint))
  }

  /**
   * a message the hub delivered to a local endpoint, stored under the hub's id from a proxy of its sender; idempotent.
   * Throws inbox_full past the inbox cap, which a redelivery, the first reply to the endpoint's own message (as in
   * send()) and relay notices skip.
   */
  admit(endpoint: string, message: Envelope): { seq: number; duplicate: boolean } {
    this.mustEndpoint(endpoint)
    const checked = this.checkEnvelope(message)
    const stored = this.tx((): { seq: number; duplicate: boolean } | { sender: string; unacked: number } => {
      const sender = this.proxyFor(message.from, message.via !== undefined)
      const had = one<{ seq: number }>(this.sql, `SELECT seq FROM deliveries WHERE message_id = ? AND endpoint = ?`, message.id, endpoint)
      if (had) return { seq: had.seq, duplicate: true }
      const unacked = this.inboxFull(endpoint, sender, message)
      if (unacked !== null) return { sender, unacked }
      this.sql.all(
        `INSERT OR IGNORE INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply, via, obj)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        message.id,
        message.thread,
        message.reply_to,
        message.kind,
        sender,
        message.to,
        message.body.text,
        message.body.mime,
        message.data_class,
        JSON.stringify(message.attachments.map((a) => ({ kind: "path", path: a.path }))),
        message.hop,
        checked.createdAt,
        checked.expiresAt,
        message.from.claims.tty === undefined ? null : message.from.claims.tty ? 1 : 0,
        message.require_reply === true && message.kind === "request" ? 1 : null,
        message.via ?? null,
        message.obj && typeof message.obj === "object" && !Array.isArray(message.obj) ? JSON.stringify(message.obj) : null,
      )
      const seq = this.insertDelivery(message.id, endpoint, checked.expiresAt)
      this.audit("inject", endpoint, message.id, { from: message.from.address, hop: message.hop })
      return { seq, duplicate: false }
    })
    if ("unacked" in stored) throw this.refuse(stored.sender, "inbox_full", `${this.addressOf(endpoint)} has ${stored.unacked} unread messages`)
    return stored
  }

  /** inject() for the hooks of a local endpoint; another machine's row (mirrored, claimed on the hub, or a sender's proxy) has none and gets nothing */
  override inject(endpoint: string, options: Parameters<RelayCore["inject"]>[1] = {}): ReturnType<RelayCore["inject"]> {
    if (this.machineOf(endpoint) !== null) return { messages: [], offered: [], hold: null, more: 0, unread: 0, block: false }
    return super.inject(endpoint, options)
  }

  /** offer() for a local endpoint's channel; another machine's row is offered nothing */
  override offer(endpoint: string, options: Parameters<RelayCore["offer"]>[1] = {}): ReturnType<RelayCore["offer"]> {
    if (this.machineOf(endpoint) !== null) return { messages: [], hold: null }
    return super.offer(endpoint, options)
  }

  /** stopHeld() for a local endpoint; another machine's row has no hooks */
  override stopHeld(endpoint: string, options: Parameters<RelayCore["stopHeld"]>[1] = {}): boolean {
    return this.machineOf(endpoint) === null && super.stopHeld(endpoint, options)
  }

  /** the endpoint's unacked count when a new delivery from `sender` would pass the inbox cap, else null */
  private inboxFull(endpoint: string, sender: string, message: Envelope): number | null {
    if (this.byId(sender)!.kind === "system") return null
    const parent =
      message.kind === "reply" && message.reply_to
        ? one<{ id: string; from_ep: string }>(this.sql, `SELECT id, from_ep FROM messages WHERE id = ?`, message.reply_to)
        : undefined
    const firstReply =
      parent?.from_ep === endpoint &&
      one(this.sql, `SELECT 1 FROM messages WHERE reply_to = ? AND from_ep = ? AND kind = 'reply' AND id != ?`, parent.id, sender, message.id) === undefined
    if (firstReply) return null
    const unacked = one<{ n: number }>(
      this.sql,
      `SELECT COUNT(*) AS n FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?`,
      endpoint,
      this.now(),
    )!.n
    return unacked >= LIMITS.inboxMax ? unacked : null
  }

  /** a publish the hub accepted for a local endpoint, kept with no deliveries so a subscriber's reply to it is known here */
  recordPublish(from: string, params: Record<string, unknown>, result: PublishResult): void {
    if (result.held || typeof result.id !== "string") return
    const sender = this.mustEndpoint(from)
    const now = this.now()
    const ttl = Number.isInteger(params.ttl_s) ? (params.ttl_s as number) : LIMITS.ttlDefaultS
    this.sql.all(
      `INSERT OR IGNORE INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, via)
       VALUES (?, ?, NULL, ?, ?, ?, ?, ?, ?, '[]', ?, ?, ?, NULL, ?)`,
      result.id,
      result.thread,
      typeof params.kind === "string" ? params.kind : "message",
      sender.id,
      result.topic,
      typeof params.body === "string" ? params.body : "",
      typeof params.mime === "string" ? params.mime : "text/markdown",
      params.data_class === "private" ? "private" : "public",
      result.hop,
      now,
      now + ttl * 1000,
      result.topic,
    )
  }

  /** on a broker, a reply to this endpoint's publish from another machine's endpoint the hub delivered it to: the hub checked it got it */
  protected override got(message: MessageRow, row: EndpointRow): boolean {
    const remote = (row as FederatedRow).remote
    if (!this.topicMachines && message.via && remote && !isForeign(remote)) return true
    return super.got(message, row)
  }

  /** a send the hub accepted for a local endpoint, stored under the hub's id with no deliveries, so replyTo() and a retried client_id work */
  recordForward(from: string, params: SendParams, result: SendResult, origin: { tty?: boolean } = {}): void {
    const sender = this.mustEndpoint(from)
    const now = this.now()
    const ttl = Number.isInteger(params.ttl_s) ? params.ttl_s! : LIMITS.ttlDefaultS
    const targets = Array.isArray(params.to) ? params.to : [params.to]
    const clientId = cleanText(params.client_id, "client_id", 128)
    const kind = params.kind ?? "message"
    this.tx(() => {
      this.sql.all(
        `INSERT OR IGNORE INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, sender_tty, require_reply)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)`,
        result.id,
        result.thread,
        params.reply_to ?? null,
        kind,
        from,
        targets.map(String).join(","),
        params.body,
        params.mime ?? "text/markdown",
        params.data_class ?? "public",
        JSON.stringify((params.attachments ?? []).map((a) => ({ kind: "path", path: a.path }))),
        result.hop,
        now,
        now + ttl * 1000,
        sender.kind === "human" ? (origin.tty === true ? 1 : 0) : null,
        params.require_reply === true && kind === "request" ? 1 : null,
      )
      if (clientId) {
        const { duplicate: _, ...stored } = result
        this.sql.all(
          `INSERT OR REPLACE INTO idempotency (from_ep, client_id, payload_hash, result, created_at) VALUES (?, ?, ?, ?, ?)`,
          from,
          clientId,
          this.forwardHash(params),
          JSON.stringify(stored),
          now,
        )
      }
      if (params.reply_to)
        this.sql.all(`UPDATE deliveries SET acked_at = ? WHERE message_id = ? AND endpoint = ? AND acked_at IS NULL`, now, params.reply_to, from)
      this.audit("forward", from, result.id, { to: result.deliveries.map((d) => d.address), kind, hop: result.hop, thread: result.thread })
    })
  }

  /**
   * records that a forwarded message reached mirrored endpoints of other machines, unacknowledged, as a hub's delivery rows would: their
   * replies then join its thread here. For links that deliver machine to machine; a hub bridge never needs it
   */
  recordRemoteDelivery(messageId: string, endpoints: string[]): void {
    this.tx(() => {
      const message = one<{ expires_at: number }>(this.sql, `SELECT expires_at FROM messages WHERE id = ?`, messageId)
      if (!message) return
      for (const endpoint of endpoints) {
        if (this.machineOf(endpoint) === null) continue
        if (one(this.sql, `SELECT 1 FROM deliveries WHERE message_id = ? AND endpoint = ?`, messageId, endpoint)) continue
        this.insertDelivery(messageId, endpoint, message.expires_at)
      }
    })
  }

  /** the earlier result of a forwarded send with this client_id, or null; a different message under the same client_id is refused */
  forwarded(from: string, params: SendParams): SendResult | null {
    const clientId = cleanText(params.client_id, "client_id", 128)
    if (!clientId) return null
    const seen = one<{ result: string; payload_hash: string; created_at: number }>(
      this.sql,
      `SELECT result, payload_hash, created_at FROM idempotency WHERE from_ep = ? AND client_id = ?`,
      from,
      clientId,
    )
    if (!seen || seen.created_at < this.now() - LIMITS.idempotencyS * 1000) return null
    if (seen.payload_hash !== this.forwardHash(params)) throw new RelayError("invalid_params", `client_id ${clientId} was already used for a different message`)
    return { ...(JSON.parse(seen.result) as SendResult), duplicate: true }
  }

  private objectiveSpace(message: Pick<Envelope, "thread" | "obj">): string | undefined {
    const item = message.obj?.item ?? (message.thread.startsWith("obj:") ? message.thread.slice(4) : null)
    return item ? one<{ space: string }>(this.sql, "SELECT space FROM obj_items WHERE id = ?", item)?.space : undefined
  }

  isObjectiveMessage(message: Pick<Envelope, "thread" | "obj">): boolean {
    return this.objHub && (!!message.obj || !!this.objectiveSpace(message))
  }

  canReceiveObjective(id: string, message: Pick<Envelope, "thread" | "obj">): boolean {
    if (!this.objHub || message.obj?.chat) return true
    const space = this.objectiveSpace(message)
    if (!space) return !message.obj
    if (this.byId(id)?.kind === "human") {
      const member = this.objController(id)
      return !!member && !!this.objPrincipal(member) && this.objectives.sees({ principal: member, kind: "member", steward: this.objSteward(member) }, space)
    }
    return !!this.objPrincipal(id) && this.objectives.sees({ principal: id, kind: "agent", steward: false }, space)
  }

  /** one delivery as the hub pushes it, or null when it is gone, acked or expired */
  delivery(seq: number): Delivery | null {
    const row = one<MessageRow & { seq: number; recipient: string; remote: string | null; claimed: number }>(
      this.sql,
      `SELECT m.*, d.seq AS seq, d.endpoint AS recipient, e.remote AS remote, e.token_hash IS NOT NULL AS claimed FROM deliveries d JOIN messages m ON m.id = d.message_id JOIN endpoints e ON e.id = d.endpoint
       WHERE d.seq = ? AND d.acked_at IS NULL AND d.expires_at > ?`,
      seq,
      this.now(),
    )
    if (row)
      return {
        seq: row.seq,
        endpoint: row.remote,
        recipient: row.recipient,
        mirrored: row.claimed === 0,
        message: this.envelope(row, undefined, row.recipient),
      }
    return this.xinbox ? (this.xinboxPage(`x.seq = ?`, [seq], 1)[0] ?? null) : null
  }

  /** the unacked deliveries to `machine`'s mirrored rows after `after` (xinbox rows after `xafter`), oldest first */
  pending(machine: string, after: number, limit = 200, xafter = after): Delivery[] {
    const deliveries = this.sql
      .all<MessageRow & { seq: number; recipient: string; remote: string }>(
        `SELECT m.*, d.seq AS seq, d.endpoint AS recipient, e.remote AS remote FROM deliveries d JOIN messages m ON m.id = d.message_id JOIN endpoints e INDEXED BY endpoints_remote ON e.id = d.endpoint
         WHERE e.remote >= ? AND e.remote < ? AND e.token_hash IS NULL AND d.acked_at IS NULL AND d.expires_at > ? AND d.seq > ? ORDER BY d.seq LIMIT ?`,
        ...prefixRange(`${machine}/`),
        this.now(),
        after,
        limit,
      )
      .map(
        (row): Delivery => ({
          seq: row.seq,
          endpoint: row.remote,
          recipient: row.recipient,
          mirrored: true,
          message: this.envelope(row, undefined, row.recipient),
        }),
      )
    if (!this.xinbox) return deliveries
    const others = this.xinboxPage(`e.remote >= ? AND e.remote < ? AND x.seq > ?`, [...prefixRange(`${machine}/`), xafter], limit)
    return others.length ? [...deliveries, ...others].sort((a, b) => a.seq - b.seq).slice(0, limit) : deliveries
  }

  /**
   * acks deliveries of `machine`'s mirrored rows only; each counts as received for the causal hop. A seq of xinbox moves its endpoint's
   * cursor instead: one row per endpoint for the whole batch, no audit
   */
  ackOn(machine: string, seqs: unknown): number {
    let acked = 0
    const batches = new Map<string, Set<number>>()
    for (const seq of seqList(seqs)) {
      const row = this.ownDelivery(machine, seq)
      if (!row) {
        const endpoint = this.ownXinbox(machine, seq)
        if (endpoint !== null) batches.set(endpoint, (batches.get(endpoint) ?? new Set()).add(seq))
        continue
      }
      this.sql.all(`UPDATE deliveries SET acked_at = ? WHERE seq = ?`, this.now(), seq)
      this.markReceived(row.endpoint, row.hop)
      acked++
    }
    if (acked) this.audit("ack", null, null, { machine, count: acked })
    for (const [endpoint, batch] of batches) acked += this.advanceCursor(endpoint, batch)
    return acked
  }

  /** a delivery `machine`'s local policy refused: acked, and a status notice from the relay to the sender */
  rejectOn(machine: string, seq: unknown, code: unknown): { notice: { seq: number; endpoint: string } | null } {
    if (!Number.isInteger(seq)) throw new RelayError("invalid_params", "seq must be an integer")
    if (typeof code !== "string" || !/^[a-z_]{1,32}$/.test(code)) throw new RelayError("invalid_params", "code is an error code")
    const row = this.ownDelivery(machine, seq as number)
    if (!row) {
      const endpoint = this.ownXinbox(machine, seq as number)
      if (endpoint === null) throw new RelayError("not_found", `no unacked delivery ${String(seq)} for ${machine}`)
      this.advanceCursor(endpoint, new Set([seq as number]))
      return { notice: null }
    }
    return this.tx(() => {
      this.sql.all(`UPDATE deliveries SET acked_at = ? WHERE seq = ?`, this.now(), seq as number)
      this.audit("reject", row.endpoint, row.message_id, { code, machine })
      const sender = this.byId(row.from_ep)
      if (!sender || sender.kind === "system" || sender.handle.startsWith(GONE_PREFIX)) return { notice: null }
      const recipient = this.byId(row.endpoint)!
      const noticeSeq = this.noticeTo(sender.id, `${this.address(recipient)} refused message ${row.message_id} (${code}).`)
      return { notice: { seq: noticeSeq, endpoint: sender.id } }
    })
  }

  protected override audit(event: string, endpoint: string | null, ref: string | null, detail: Record<string, unknown>): void {
    if (event === "refuse" && this.refusalsPerMinute !== null) {
      const minute = Math.floor(this.now() / 60_000)
      const code = String(detail.code)
      let budget = this.refusals.get(code)
      if (!budget) {
        budget = { minute, written: 0, suppressed: 0 }
        this.refusals.set(code, budget)
      }
      if (budget.minute !== minute) Object.assign(budget, { minute, written: 0 })
      if (budget.written >= this.refusalsPerMinute) {
        budget.suppressed++
        return
      }
      budget.written++
      if (budget.suppressed) {
        detail = { ...detail, suppressed: budget.suppressed }
        budget.suppressed = 0
      }
    }
    super.audit(event, endpoint, ref, detail)
  }

  /** an audit row from outside the core (hub events: machine binds, releases, revocations) */
  record(event: string, endpoint: string | null, ref: string | null, detail: Record<string, unknown>): void {
    this.audit(event, endpoint, ref, detail)
  }

  /**
   * drops what expired, and with xinbox the rows received over XINBOX_KEEP_MS ago that expired or were acked that long ago, keeping
   * the highest seq they held as the floor of the next one
   */
  override sweep(): void {
    super.sweep()
    if (this.observed.size) {
      const live = new Set(
        this.sql.all<{ id: string }>(`SELECT id FROM endpoints WHERE substr(handle, 1, ?) != ?`, GONE_PREFIX.length, GONE_PREFIX).map((row) => row.id),
      )
      for (const id of this.observed.keys()) if (!live.has(id)) this.observed.delete(id)
    }
    if (!this.xinbox) return
    this.xfloor()
    const now = this.now()
    const settled = now - XINBOX_KEEP_MS
    this.sql.all(
      `DELETE FROM xinbox WHERE at <= ? AND (expires_at <= ? OR EXISTS (SELECT 1 FROM xcursor c WHERE c.endpoint = xinbox.endpoint
         AND ((xinbox.seq <= c.acked_seq AND c.at <= ?) OR (xinbox.seq <= c.old_seq AND c.old_at <= ?))))`,
      settled,
      now,
      settled,
      settled,
    )
    this.sql.all(`DELETE FROM xcursor WHERE endpoint NOT IN (SELECT endpoint FROM xinbox)`)
  }

  // other accounts (the hosted relay)

  /** the mirrored row of `<machine>/<handle>` (a bridge's, never a direct client's), or null */
  xendpoint(remote: string): XEndpoint | null {
    const row = this.byRemote(remote)
    return row && row.token_hash === null && row.kind !== "system" && !isForeign(remote) ? this.xview(row) : null
  }

  /** the mirrored row an endpoint id is, or null for anything else */
  xsender(endpoint: string): XEndpoint | null {
    const row = this.byId(endpoint) as FederatedRow | undefined
    return row?.remote && row.token_hash === null && row.kind !== "system" && !isForeign(row.remote) ? this.xview(row) : null
  }

  /** every mirrored row, for discovery */
  xendpoints(): XEndpoint[] {
    return this.sql
      .all<FederatedRow>(`SELECT * FROM endpoints WHERE remote IS NOT NULL AND token_hash IS NULL AND kind != 'system' ORDER BY remote`)
      .filter((row) => !isForeign(row.remote!))
      .map((row) => this.xview(row))
  }

  /** the xinbox row `id` delivered to the endpoint `endpoint` (an id), or null */
  xreceived(endpoint: string, id: string): XInboxRow | null {
    return this.xinbox ? (one<XInboxRow>(this.sql, `SELECT * FROM xinbox WHERE endpoint = ? AND id = ?`, endpoint, id) ?? null) : null
  }

  /** the account an unacked or kept xinbox row `seq` came from, or null for a delivery of this account */
  xaccountOf(seq: number): string | null {
    return this.xinbox ? (one<{ from_account: string }>(this.sql, `SELECT from_account FROM xinbox WHERE seq = ?`, seq)?.from_account ?? null) : null
  }

  /** the earlier row of a message from `fromAccount` under `clientId`, or null */
  xduplicate(fromAccount: string, clientId: string): { id: string; acked: boolean } | null {
    const row = one<{ id: string; seq: number; endpoint: string }>(
      this.sql,
      `SELECT id, seq, endpoint FROM xinbox WHERE from_account = ? AND client_id = ?`,
      fromAccount,
      clientId,
    )
    if (!row) return null
    const cursor = one<{ acked_seq: number }>(this.sql, `SELECT acked_seq FROM xcursor WHERE endpoint = ?`, row.endpoint)?.acked_seq ?? 0
    return { id: row.id, acked: row.seq <= cursor }
  }

  /** what `fromAccount` sent here: from `sender` to `endpoint` in the last minute and hour (each with its oldest), and since `since` */
  xcounts(
    fromAccount: string,
    sender: string,
    endpoint: string,
    since: number,
  ): { minute: number; minuteAt: number | null; hour: number; hourAt: number | null; day: number } {
    const now = this.now()
    const pair = one<{ minute: number; minute_at: number | null; hour: number; hour_at: number | null }>(
      this.sql,
      `SELECT COALESCE(SUM(at > ?), 0) AS minute, MIN(CASE WHEN at > ? THEN at END) AS minute_at, COUNT(*) AS hour, MIN(at) AS hour_at FROM xinbox
       WHERE from_account = ? AND sender = ? AND endpoint = ? AND at > ?`,
      now - 60_000,
      now - 60_000,
      fromAccount,
      sender,
      endpoint,
      now - 3_600_000,
    )!
    const day = one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM xinbox WHERE from_account = ? AND at >= ?`, fromAccount, since)!.n
    return { minute: pair.minute, minuteAt: pair.minute_at, hour: pair.hour, hourAt: pair.hour_at, day }
  }

  /** an endpoint's unread messages: its unacked, unexpired xinbox rows and deliveries */
  xunread(endpoint: XEndpoint): number {
    const now = this.now()
    return one<{ n: number }>(
      this.sql,
      `SELECT (SELECT COUNT(*) FROM xinbox x WHERE x.endpoint = ? AND x.expires_at > ? AND x.seq > COALESCE((SELECT acked_seq FROM xcursor WHERE endpoint = x.endpoint), 0))
         + (SELECT COUNT(*) FROM deliveries WHERE endpoint = ? AND acked_at IS NULL AND expires_at > ?) AS n`,
      endpoint.id,
      now,
      endpoint.id,
      now,
    )!.n
  }

  /** the accounts whose xinbox rows may be read out now; null (unknown) reads none */
  xsenders(accounts: Set<string> | null): void {
    this.xfrom = accounts
  }

  /** deletes the xinbox rows of every account but `keep`; how many it deleted */
  xprune(keep: Set<string>): number {
    if (!this.xinbox) return 0
    const json = JSON.stringify([...keep])
    if (!one(this.sql, `SELECT 1 FROM xinbox WHERE from_account NOT IN (SELECT value FROM json_each(?)) LIMIT 1`, json)) return 0
    this.xfloor()
    return this.sql.all(`DELETE FROM xinbox WHERE from_account NOT IN (SELECT value FROM json_each(?)) RETURNING seq`, json).length
  }

  xthreadCount(endpoint: string, thread: string): number {
    return one<{ n: number }>(this.sql, `SELECT COUNT(*) AS n FROM xinbox WHERE endpoint = ? AND thread = ?`, endpoint, thread)!.n
  }

  /** one xinbox row under the next seq; null when a row of the same sender and client_id is there already */
  xinsert(row: Omit<XInboxRow, "seq">): number | null {
    return (
      one<{ seq: number }>(
        this.sql,
        `INSERT INTO xinbox (seq, id, from_account, client_id, endpoint, sender, message, thread, grant, expires_at, at) SELECT 1 + ${SEQ_TOP}, ?, ?, ?, ?, ?, ?, ?, ?, ?, ? WHERE true
         ON CONFLICT (from_account, client_id) DO NOTHING RETURNING seq`,
        row.id,
        row.from_account,
        row.client_id,
        row.endpoint,
        row.sender,
        row.message,
        row.thread,
        row.grant,
        row.expires_at,
        row.at,
      )?.seq ?? null
    )
  }

  /** a value of the cross-account state, written once */
  xstate(key: string, init: () => string): string {
    const found = one<{ value: string }>(this.sql, `SELECT value FROM xstate WHERE key = ?`, key)
    if (found) return found.value
    const value = init()
    this.sql.all(`INSERT INTO xstate (key, value) VALUES (?, ?) ON CONFLICT (key) DO NOTHING`, key, value)
    return one<{ value: string }>(this.sql, `SELECT value FROM xstate WHERE key = ?`, key)!.value
  }

  private xview(row: EndpointRow): XEndpoint {
    const remote = (row as FederatedRow).remote!
    return {
      id: row.id,
      remote,
      machine: machinePart(remote),
      handle: handlePart(remote),
      kind: row.kind,
      depth: row.kind === "agent" ? row.depth : null,
      harness: row.harness,
      presence: this.view(row).presence,
    }
  }

  /** unacked, unexpired xinbox rows of mirrored endpoints from the accounts xsenders() named, as deliveries, by `where` over `x` */
  private xinboxPage(where: string, params: SqlValue[], limit: number): Delivery[] {
    if (!this.xfrom?.size) return []
    return this.sql
      .all<{ seq: number; endpoint: string; message: string; recipient: string }>(
        `SELECT x.seq AS seq, e.remote AS endpoint, x.message AS message, e.id AS recipient FROM xinbox x JOIN endpoints e ON e.id = x.endpoint AND e.remote IS NOT NULL AND e.token_hash IS NULL
         WHERE ${where} AND x.expires_at > ? AND x.from_account IN (SELECT value FROM json_each(?))
         AND x.seq > COALESCE((SELECT acked_seq FROM xcursor WHERE endpoint = x.endpoint), 0) ORDER BY x.seq LIMIT ?`,
        ...params,
        this.now(),
        JSON.stringify([...this.xfrom]),
        limit,
      )
      .map((row) => ({ seq: row.seq, endpoint: row.endpoint, recipient: row.recipient, mirrored: true, message: JSON.parse(row.message) as Envelope }))
  }

  /** the endpoint id of an unacked xinbox seq of `machine`'s mirrored rows, or null */
  private ownXinbox(machine: string, seq: number): string | null {
    if (!this.xinbox) return null
    return (
      one<{ endpoint: string }>(
        this.sql,
        `SELECT x.endpoint AS endpoint FROM xinbox x JOIN endpoints e ON e.id = x.endpoint WHERE x.seq = ? AND e.remote >= ? AND e.remote < ? AND e.token_hash IS NULL
         AND x.seq > COALESCE((SELECT acked_seq FROM xcursor WHERE endpoint = x.endpoint), 0)`,
        seq,
        ...prefixRange(`${machine}/`),
      )?.endpoint ?? null
    )
  }

  /**
   * moves an endpoint's cursor over the leading run of its unacked, unexpired rows that `batch` names, in one write or none; a seq past
   * a row it does not name stays unacked and replays. How many rows it moved over
   */
  private advanceCursor(endpoint: string, batch: Set<number>): number {
    const now = this.now()
    const cursor = one<{ acked_seq: number }>(this.sql, `SELECT acked_seq FROM xcursor WHERE endpoint = ?`, endpoint)?.acked_seq ?? 0
    let to = cursor
    let moved = 0
    for (const { seq } of this.sql.all<{ seq: number }>(
      `SELECT seq FROM xinbox WHERE endpoint = ? AND seq > ? AND seq <= ? AND expires_at > ? ORDER BY seq`,
      endpoint,
      cursor,
      Math.max(...batch),
      now,
    )) {
      if (!batch.has(seq)) break
      to = seq
      moved++
    }
    if (to === cursor) return 0
    // the checkpoint (old_seq, old_at) rolls to the previous position at most once a day, so the sweep can tell rows acked a day ago
    this.sql.all(
      `INSERT INTO xcursor (endpoint, acked_seq, at) VALUES (?, ?, ?) ON CONFLICT (endpoint) DO UPDATE SET
         old_seq = CASE WHEN old_at IS NULL OR excluded.at - old_at >= ? THEN acked_seq ELSE old_seq END,
         old_at = CASE WHEN old_at IS NULL OR excluded.at - old_at >= ? THEN at ELSE old_at END,
         acked_seq = excluded.acked_seq, at = excluded.at`,
      endpoint,
      to,
      now,
      XINBOX_KEEP_MS,
      XINBOX_KEEP_MS,
    )
    return moved
  }

  /** when the holder part of a mirrored agent's incarnation moved, drops its xinbox rows and deliveries: they were the earlier holder's */
  private dropEarlierHolder(row: FederatedRow, incarnation: string | null | undefined): boolean {
    const holder = (value: string | null | undefined) => (value?.includes(".") ? value.slice(0, value.indexOf(".")) : null)
    const was = holder(row.incarnation)
    const next = holder(incarnation)
    if (was === null || next === null || was === next) return false
    let xinbox = 0
    if (this.xinbox) {
      this.xfloor()
      xinbox = this.sql.all(`DELETE FROM xinbox WHERE endpoint = ? RETURNING seq`, row.id).length
    }
    const deliveries = this.sql.all(`DELETE FROM deliveries WHERE endpoint = ? RETURNING seq`, row.id).length
    this.audit("mirror_reset", row.id, null, { target: row.remote, xinbox, deliveries })
    return true
  }

  /** keeps the highest xinbox seq as the floor of the next one, before rows are deleted */
  private xfloor(): void {
    const top = one<{ n: number | null }>(this.sql, `SELECT MAX(seq) AS n FROM xinbox`)!.n
    const floor = Number(one<{ value: string }>(this.sql, `SELECT value FROM xstate WHERE key = 'seq_floor'`)?.value ?? 0)
    if (top !== null && top > floor)
      this.sql.all(`INSERT INTO xstate (key, value) VALUES ('seq_floor', ?) ON CONFLICT (key) DO UPDATE SET value = excluded.value`, String(top))
  }

  // internals

  private ownDelivery(machine: string, seq: number): { endpoint: string; message_id: string; from_ep: string; hop: number } | undefined {
    return one(
      this.sql,
      `SELECT d.endpoint AS endpoint, d.message_id AS message_id, m.from_ep AS from_ep, m.hop AS hop FROM deliveries d JOIN messages m ON m.id = d.message_id JOIN endpoints e ON e.id = d.endpoint
       WHERE d.seq = ? AND d.acked_at IS NULL AND e.remote >= ? AND e.remote < ? AND e.token_hash IS NULL`,
      seq,
      ...prefixRange(`${machine}/`),
    )
  }

  private noticeTo(endpoint: string, text: string): number {
    const system = this.byHandle(SYSTEM_HANDLE)!
    const now = this.now()
    const id = newId("msg", now)
    const expires = now + LIMITS.ttlDefaultS * 1000
    this.sql.all(
      `INSERT INTO messages (id, thread, reply_to, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at)
       VALUES (?, ?, NULL, 'status', ?, ?, ?, 'text/plain', 'public', '[]', 0, ?, ?)`,
      id,
      newId("thr", now),
      system.id,
      this.addressOf(endpoint),
      text,
      now,
      expires,
    )
    return this.insertDelivery(id, endpoint, expires)
  }

  private forwardHash(params: SendParams): string {
    const targets = (Array.isArray(params.to) ? params.to : [params.to]).map(String).sort()
    return this.hash(
      JSON.stringify([
        "forward",
        targets,
        params.body,
        params.kind ?? "message",
        params.thread ?? null,
        params.reply_to ?? null,
        params.data_class ?? "public",
        (params.attachments ?? []).map((a) => a.path).sort(),
        params.mime ?? null,
        params.ttl_s ?? null,
      ]),
    )
  }

  /** a message from another account passes the recipient's in lists by `acct:`, or as a reply to the recipient's own message to that sender */
  private checkForeignIn(sender: EndpointRow, recipient: EndpointRow, parent: MessageRow | undefined): void {
    if (parent && parent.from_ep === recipient.id && parent.to_addr.split(",").some((to) => to.trim() === this.address(sender))) return
    if (parent?.via && parent.from_ep === recipient.id && !this.topicMachines) return
    const admission = this.crossAdmission(recipient.id, "in", this.scopeNode(sender))
    if (admission.ok) return
    this.audit("scope_refused", sender.id, null, { from: this.address(sender), to: this.address(recipient), dir: "in", reason: admission.why })
    throw new RelayError("not_found", `no endpoint ${this.address(recipient)}`)
  }

  /** the stand-in row of another account's sender: `@<account>/<machine>/<handle>`, or `@<account>/me` for its human at a terminal */
  private foreignProxy(from: Envelope["from"]): string {
    const bad = () => new RelayError("invalid_params", `the sender ${String(from.address)} is not an endpoint of a contact`)
    const account = from.account
    if (typeof account !== "string" || !ACCOUNT_HANDLE.test(account) || this.isLocalUser(account) || from.user !== account) throw bad()
    let remote: string
    if (from.human === true) {
      if (from.address !== `${account}/me`) throw bad()
      remote = `@${account}/me`
    } else {
      const parsed = this.foreignAccount(from.address)
      if (!parsed || parsed.account !== account) throw bad()
      remote = `@${account}/${parsed.machine}/${parsed.handle}`
    }
    const harness = from.claims.harness && validHarness(from.claims.harness) ? from.claims.harness : null
    const existing = this.byRemote(remote)
    const id = existing?.id ?? this.insertProxy(remote, from.human === true ? "human" : "agent", harness, from.auth)
    if (existing && existing.harness !== harness) this.sql.all(`UPDATE endpoints SET harness = ? WHERE id = ?`, harness, id)
    return id
  }

  /** the row a hub delivery's sender is kept as: a proxy of another machine's, or with `topic`, this machine's own endpoint it names */
  private proxyFor(from: Envelope["from"], topic = false): string {
    if (from.auth === "contact") return this.foreignProxy(from)
    const prefix = `${from.user}/`
    if (!from.address.startsWith(prefix)) throw new RelayError("invalid_params", "the sender's address is not of its user")
    const rest = from.address.slice(prefix.length)
    const remote = rest.includes("/") ? rest : `${from.user}/${rest}`
    if (!REMOTE.test(remote)) throw new RelayError("invalid_params", `the sender's address ${from.address} is not valid`)
    const handle = handlePart(remote)
    if (topic && this.machine !== null && machinePart(remote) === this.machine) {
      const local = handle === "" ? this.byHandle(HUMAN_HANDLE) : validHandle(handle) ? this.byHandle(handle) : undefined
      if (local && !(local as FederatedRow).remote) return local.id
    }
    const kind: EndpointKind = handle === "" ? "human" : rest.includes("/") ? "agent" : "system"
    const harness = from.claims.harness && validHarness(from.claims.harness) ? from.claims.harness : null
    const model = cleanText(from.claims.model, "model", 128)
    const existing = this.byRemote(remote)
    const id = existing?.id ?? this.insertProxy(remote, kind, harness, from.auth)
    if (!existing || existing.harness !== harness || existing.model !== model || existing.auth !== from.auth) {
      this.sql.all(`UPDATE endpoints SET harness = ?, model = ?, auth = ? WHERE id = ?`, harness, model, from.auth, id)
    }
    return id
  }

  private checkEnvelope(message: Envelope): { createdAt: number; expiresAt: number } {
    const bad = (what: string) => new RelayError("invalid_params", `the message's ${what} is not valid`)
    if (!message || typeof message !== "object") throw bad("shape")
    if (typeof message.id !== "string" || !MESSAGE_ID.test(message.id)) throw bad("id")
    if (typeof message.thread !== "string" || !message.thread || message.thread.length > 128) throw bad("thread")
    if (message.reply_to !== null && (typeof message.reply_to !== "string" || message.reply_to.length > 128)) throw bad("reply_to")
    if (!MESSAGE_KINDS.includes(message.kind)) throw bad("kind")
    if (typeof message.to !== "string" || message.to.length > 4096) throw bad("to")
    if (!message.body || typeof message.body.text !== "string" || typeof message.body.mime !== "string" || message.body.mime.length > 64) throw bad("body")
    if (new TextEncoder().encode(message.body.text).length > LIMITS.bodyBytes)
      throw new RelayError("too_large", `the body is more than ${LIMITS.bodyBytes} bytes`)
    if (message.data_class !== "public" && message.data_class !== "private") throw bad("data_class")
    if (
      !Array.isArray(message.attachments) ||
      message.attachments.length > LIMITS.attachments ||
      message.attachments.some((a) => a?.kind !== "path" || typeof a.path !== "string" || !a.path.startsWith("/"))
    )
      throw bad("attachments")
    if (!Number.isInteger(message.hop) || message.hop < 0) throw bad("hop")
    if (message.via !== undefined && (typeof message.via !== "string" || message.via.length > 160 || !TOPIC_VIA.test(message.via))) throw bad("via")
    if (message.obj !== undefined) {
      const o = message.obj as Record<string, unknown> | null
      const field = (v: unknown) => typeof v === "string" && v.length > 0 && v.length <= 128
      if (!o || typeof o !== "object" || !field(o.space) || !field(o.item) || !field(o.type) || !Number.isInteger(o.seq)) throw bad("obj")
    }
    const from = message.from
    if (!from || typeof from.address !== "string" || typeof from.user !== "string" || !from.claims || !AUTHS.includes(from.auth)) throw bad("sender")
    if (from.claims.tty !== undefined && typeof from.claims.tty !== "boolean") throw bad("sender")
    const createdAt = Date.parse(message.created_at)
    const expiresAt = Date.parse(message.expires_at)
    if (!Number.isFinite(createdAt) || !Number.isFinite(expiresAt)) throw bad("timestamps")
    const secret = findSecret(message.body.text)
    if (secret) throw new RelayError("secret_refused", `the message looks like it carries a credential (${secret})`)
    return { createdAt, expiresAt }
  }

  private parseView(value: unknown, sources: boolean): ParsedView {
    if (!value || typeof value !== "object" || Array.isArray(value)) throw new RelayError("invalid_params", "an endpoint is an object")
    const view = value as Partial<MirrorView> & { chat_source?: unknown }
    if (typeof view.address !== "string") throw new RelayError("invalid_params", "an endpoint needs an address")
    const handle = view.address.slice(view.address.lastIndexOf("/") + 1)
    const kind = view.kind
    if (kind !== "agent" && kind !== "human") throw new RelayError("invalid_params", "an endpoint's kind is agent or human")
    if (kind === "human" ? handle !== "" : !validHandle(handle))
      throw new RelayError("invalid_params", `${JSON.stringify(view.address)} is not a valid endpoint address`)
    const harness = cleanText(view.harness, "harness", 32)
    if (harness !== null && !validHarness(harness)) throw new RelayError("invalid_params", `harness ${JSON.stringify(harness)} is not a valid name`)
    let status: { state: StatusState; note: string } | null = null
    if (view.status) {
      if (!STATUS_STATES.includes(view.status.state)) throw new RelayError("invalid_params", `state must be one of ${STATUS_STATES.join(", ")}`)
      status = { state: view.status.state, note: cleanText(view.status.note, "note", LIMITS.noteChars) ?? "" }
    }
    const presence = view.presence ?? "offline"
    if (!PRESENCES.includes(presence)) throw new RelayError("invalid_params", "presence is online, idle, offline or hibernated")
    const parsedSeen = parseTimestamp(view.last_seen)
    const parsedActive = kind === "agent" ? parseTimestamp(view.active_at) : null
    const out = {
      handle,
      kind,
      harness,
      model: cleanText(view.model, "model", 128),
      cwd: cleanText(view.cwd, "cwd", 1024),
      labels: JSON.stringify(cleanLabels(view.labels)),
      status,
      presence,
      lastSeen: parsedSeen,
      activeAt: parsedActive === null ? null : Math.min(parsedActive, this.now()),
      scope: kind === "agent" ? parseScope(view) : {},
      was: kind === "agent" && typeof view.was === "string" && validHandle(view.was) && view.was !== handle ? view.was : null,
    }
    const leaked = [handle, out.model, out.cwd, out.labels, status?.note, out.scope.title].map((v) => (v ? findSecret(v) : null)).find(Boolean)
    if (leaked) throw new RelayError("secret_refused", `an endpoint looks like it carries a credential (${leaked})`)
    return sources ? { ...out, chatSource: chatReport(view.chat_source, kind, out.scope.incarnation) } : out
  }

  private diff(before: FederatedRow | undefined, after: EndpointRow): MirrorChange | null {
    const view = this.remoteView(after)
    if (!before) return { view, added: true, presence: true, status: true }
    const was = this.view(before)
    const presence = was.presence !== view.presence
    const status = before.status_state !== after.status_state || before.status_note !== after.status_note
    const other = (
      ["kind", "harness", "model", "cwd", "labels", "title", "wake", "tree", "parent_ep", "parent_addr", "depth", "rules", "caps", "incarnation"] as const
    ).some((field) => before[field] !== (after as FederatedRow)[field])
    return presence || status || other ? { view, added: false, presence, status } : null
  }

  private remoteView(row: EndpointRow): RemoteView {
    const remote = (row as FederatedRow).remote
    const view: RemoteView = { ...this.view(row), machine: remote ? machinePart(remote) : (this.machine ?? "") }
    if (row.kind !== "agent") return view
    const handle = (id: string | null) => {
      const other = id ? (this.byId(id) as FederatedRow | undefined) : undefined
      return other?.remote ? handlePart(other.remote) : null
    }
    const depth = row.depth ?? (remote && this.placedRoot(row) ? 0 : null)
    return {
      ...view,
      tree: depth === null ? null : row.tree ? handle(row.tree) : remote ? handlePart(remote) : row.handle,
      parent_ep: handle(row.parent_ep),
      depth,
      parent_addr: row.parent_addr ?? null,
      rules: row.rules ? (JSON.parse(row.rules) as MirrorRules) : null,
      caps: row.caps ? this.wireCaps(JSON.parse(row.caps) as ScopeCaps) : null,
      incarnation: (row as FederatedRow).incarnation ?? null,
    }
  }

  /**
   * the place each agent of a mirror batch gets, worked out here: a root is a view with no parent and depth 0; a child sits one below its
   * parent, which must be an agent this machine mirrors; anything else (a parent on another machine or not mirrored, a cycle, a root
   * claiming depth) is unknown. Undefined when the view says nothing about its place.
   */
  private placer(machine: string, batch: { view: ParsedView; before: FederatedRow | undefined }[]): (handle: string) => Placement | undefined {
    const agents = new Map(batch.filter((entry) => entry.view.kind === "agent").map((entry) => [entry.view.handle, entry]))
    const memo = new Map<string, Placement | undefined>()
    const place = (handle: string, trail: string[]): Placement | undefined => {
      if (trail.includes(handle) || trail.length > LIMITS.depthMax) return UNKNOWN
      if (memo.has(handle)) return memo.get(handle)
      const { parent, depth } = agents.get(handle)!.view.scope
      let result: Placement | undefined
      if (parent === undefined && depth === undefined) result = undefined
      else if (parent === undefined) result = UNKNOWN
      else if (parent === null) result = depth === 0 ? { tree: null, parent_ep: null, depth: 0 } : UNKNOWN
      else {
        const row = validHandle(parent) ? this.byRemote(`${machine}/${parent}`) : undefined
        if (!row || row.token_hash !== null || row.kind !== "agent") result = UNKNOWN
        else {
          const up = agents.has(parent)
            ? (place(parent, [...trail, handle]) ?? (agents.get(parent)!.before ? stored(agents.get(parent)!.before!) : UNKNOWN))
            : stored(row)
          result = up.depth === null || up.depth + 1 > LIMITS.depthMax ? UNKNOWN : { tree: up.tree ?? row.id, parent_ep: row.id, depth: up.depth + 1 }
        }
      }
      if (!trail.length) memo.set(handle, result)
      return result
    }
    return (handle) => place(handle, [])
  }

  /** an agent row's place, rules, caps, title and incarnation after a view: what it left out stays, unless the endpoint is a new incarnation */
  private scopeColumns(machine: string, scope: ParsedScope, row: FederatedRow, placement: Placement | undefined): Partial<FederatedRow> {
    const fresh = scope.incarnation !== undefined && scope.incarnation !== null && row.incarnation !== null && scope.incarnation !== row.incarnation
    const place = placement ?? (fresh ? UNKNOWN : stored(row))
    let caps = fresh ? null : row.caps
    if (scope.caps !== undefined) {
      const next = this.localCaps(machine, scope.caps ?? { caps: [], allow: {} })
      const merged = fresh || !row.caps ? next : stickyCaps(JSON.parse(row.caps) as ScopeCaps, next)
      caps = merged.caps.length || Object.keys(merged.allow).length ? JSON.stringify(merged) : null
    }
    const rules = scope.rules !== undefined ? scope.rules : fresh ? null : undefined
    const linked = scope.parentAddr !== undefined ? scope.parentAddr : fresh ? null : row.parent_addr
    // A discarded loop is still evidence against a root. Only a fresh placement can restore it.
    const root = scope.parent === null && scope.depth === 0 && scope.parentAddr === null
    const keep =
      !fresh &&
      row.auth === "account+bridge" &&
      place.depth === 0 &&
      linked === null &&
      (scope.incarnation === undefined || scope.incarnation === row.incarnation)
    return {
      ...(this.objHub ? { obj_controller: root ? this.binder(machine) : keep ? (row.obj_controller ?? null) : null } : {}),
      ...place,
      parent_addr: linked !== null && (place.parent_ep !== null || this.loops(row, linked)) ? null : linked,
      rules: rules === undefined ? row.rules : rules && (rules.in || rules.out) ? JSON.stringify(rules) : null,
      caps,
      title: scope.title !== undefined ? scope.title : fresh ? null : row.title,
      wake: scope.wake !== undefined ? scope.wake : fresh ? null : row.wake,
      incarnation: scope.incarnation ?? row.incarnation,
    }
  }

  /** whether a link of `row` under `key` closes a cycle in what this relay mirrors */
  private loops(row: EndpointRow, key: string): boolean {
    const parent = this.byKey(key)
    const own = this.keyOf(row)
    return parent !== undefined && this.reachesUp(parent, new Set([row.id, ...(own === null ? [] : [own])]))
  }

  /** wire caps of `machine` with their `ep:<handle>` references as this core's row ids; an endpoint the machine does not mirror is `gone`, which admits nothing */
  private localCaps(machine: string, caps: ScopeCaps): ScopeCaps {
    const ref = (value: string) => {
      if (REFS.has(value)) return value
      const handle = value.startsWith("ep:") ? value.slice(3) : ""
      const row = validHandle(handle) ? this.byRemote(`${machine}/${handle}`) : undefined
      return row && row.token_hash === null && row.kind === "agent" ? row.id : "gone"
    }
    return mapRefs(caps, ref)
  }

  /** caps with this core's row ids named as `ep:<handle>`, as they cross machines */
  private wireCaps(caps: ScopeCaps): MirrorCaps {
    const ref = (value: string) => {
      if (REFS.has(value)) return value
      const row = this.byId(value) as FederatedRow | undefined
      if (row?.kind === "human" && !row.remote && row.handle === HUMAN_HANDLE) return "human"
      if (row?.kind !== "agent") return "gone"
      return `ep:${row.remote ? handlePart(row.remote) : row.handle}`
    }
    const mapped = mapRefs(caps, ref)
    return { caps: mapped.caps, allow: mapped.allow }
  }

  private insertRemote(remote: string, kind: EndpointKind | "system", harness: string | null, auth: RelayAuth | null, now: number): string {
    const id = newId("ep", now)
    this.sql.all(
      `INSERT INTO endpoints (id, handle, kind, harness, labels, created_at, remote, auth) VALUES (?, ?, ?, ?, '{}', ?, ?, ?)`,
      id,
      `_r_${id}`,
      kind,
      harness,
      now,
      remote,
      auth,
    )
    return id
  }

  private rememberController(id: string): void {
    const controller = this.contributionController(id)
    if (controller) this.sql.all("UPDATE endpoints SET obj_controller = ? WHERE id = ?", controller, id)
  }

  private retire(id: string): void {
    const before = this.changing([id])
    if (this.objHub) this.rememberController(id)
    this.sql.all(`UPDATE endpoints SET handle = ? || id, remote = NULL, token_hash = NULL, connections = 0 WHERE id = ?`, GONE_PREFIX, id)
    this.dropPeek(id)
    this.changed([id], before)
    if (this.byId(id)?.kind === "agent") this.objReleaseLane(id)
  }

  /** on an objectives hub: a retired agent's open items go to its spawn parent (SPEC 21.6) */
  private objReleaseLane(id: string): void {
    if (this.objHub) this.objectives.release(id, "parent", true)
  }

  /** a new proxy row, within the endpoint cap */
  private insertProxy(remote: string, kind: EndpointKind | "system", harness: string | null, auth: RelayAuth): string {
    this.checkCap()
    return this.insertRemote(remote, kind, harness, auth, this.now())
  }

  /** refuses `adding` more rows past the endpoint cap, naming the count it would reach */
  private checkCap(adding = 1): void {
    if (this.endpointCap === null || this.endpointCap === Infinity) return
    const live = one<{ n: number }>(
      this.sql,
      `SELECT COUNT(*) AS n FROM endpoints WHERE kind != 'system' AND substr(handle, 1, ?) != ?`,
      GONE_PREFIX.length,
      GONE_PREFIX,
    )!.n
    if (live + adding > this.endpointCap)
      throw new RelayError(
        "too_large",
        `at most ${this.endpointCap} endpoints on this relay, and this needs ${live + adding}; the deployment raises the endpoints key of SCP_LIMITS`,
      )
  }

  private checkMachine(machine: string): void {
    if (typeof machine !== "string" || !MACHINE_NAME.test(machine))
      throw new RelayError("invalid_params", `machine ${JSON.stringify(machine)} is not a valid name`)
  }

  private byRemote(remote: string): FederatedRow | undefined {
    const known = this.applying?.byRemote.get(remote)
    if (known !== undefined) return known ?? undefined
    return one<FederatedRow>(this.sql, `SELECT * FROM endpoints WHERE remote = ?`, remote)
  }

  protected override byId(id: string): EndpointRow | undefined {
    return this.applying?.byId.get(id) ?? super.byId(id)
  }

  /**
   * the mirrored rows a mirror's `was` moves, by the handle each moves to, all read before any moves (SPEC 14.2). A handle the same mirror
   * renames away is free for another row, so a swap or a chain keeps each row's id and queued mail. A move onto a handle a row keeps is
   * dropped, and that view updates the row it names.
   */
  private renames(machine: string, views: ParsedView[]): Map<string, FederatedRow> {
    const away = new Set(views.flatMap((view) => (view.was === null ? [] : [view.was])))
    const moves = new Map<string, FederatedRow>()
    const taken = new Set<string>()
    for (const view of views) {
      if (view.was === null || (this.byRemote(`${machine}/${view.handle}`) && !away.has(view.handle))) continue
      const old = this.byRemote(`${machine}/${view.was}`)
      if (!old || old.token_hash !== null || taken.has(old.id)) continue
      taken.add(old.id)
      moves.set(view.handle, old)
    }
    for (let dropped = true; dropped; ) {
      dropped = false
      const leaving = new Set([...moves.values()].map((row) => row.id))
      for (const [handle, row] of moves) {
        const held = this.byRemote(`${machine}/${handle}`)
        if (held && held.id !== row.id && !leaving.has(held.id)) {
          moves.delete(handle)
          dropped = true
        }
      }
    }
    return moves
  }

  /** a link to a handle the same mirror renamed away, and no row took, follows the rename */
  private followLink(scope: ParsedScope, followed: Map<string, string>): ParsedScope {
    const to = typeof scope.parentAddr === "string" ? followed.get(scope.parentAddr) : undefined
    return to === undefined ? scope : { ...scope, parentAddr: to }
  }

  private childrenOf(remote: string): string[] {
    return this.sql.all<{ id: string }>(`SELECT id FROM endpoints WHERE parent_addr = ?`, remote).map((row) => row.id)
  }

  /** the rows a mirror of `views` looks up by remote (each view's own, its former handle's and its parent's), read in one statement */
  private applyingRows(machine: string, views: ParsedView[]): NonNullable<FederatedCore["applying"]> {
    const keys = new Set<string>()
    for (const view of views) {
      keys.add(`${machine}/${view.handle}`)
      if (view.was !== null) keys.add(`${machine}/${view.was}`)
      if (typeof view.scope.parent === "string" && validHandle(view.scope.parent)) keys.add(`${machine}/${view.scope.parent}`)
    }
    const applying = { byRemote: new Map<string, FederatedRow | null>([...keys].map((key) => [key, null])), byId: new Map<string, FederatedRow>() }
    for (const row of this.sql.all<FederatedRow>(`SELECT * FROM endpoints WHERE remote IN (SELECT value FROM json_each(?))`, JSON.stringify([...keys]))) {
      applying.byRemote.set(row.remote!, row)
      applying.byId.set(row.id, row)
    }
    return applying
  }

  /** `row` as a mirror just wrote it */
  private applied(row: FederatedRow): void {
    if (!this.applying) return
    if (row.remote) this.applying.byRemote.set(row.remote, row)
    this.applying.byId.set(row.id, row)
  }

  /** a judge status notice to `endpoint` from the relay; its delivery seq */
  judgeNoticeTo(endpoint: string, text: string): number {
    return this.noticeTo(endpoint, text)
  }
}

const stored = (row: FederatedRow): Placement => ({ tree: row.tree, parent_ep: row.parent_ep, depth: row.depth })

function mapRefs(caps: ScopeCaps, ref: (value: string) => string): ScopeCaps {
  const entries = (list: ScopeEntry[]) => list.map((entry) => (entry.via === undefined ? entry : { ...entry, via: ref(entry.via) }))
  return {
    caps: caps.caps.map((cap) => ({ ...cap, by: ref(cap.by), sels: entries(cap.sels) })),
    allow: Object.fromEntries(Object.entries(caps.allow ?? {}).map(([key, list]) => [key, entries(list)])),
  }
}

/** a later view's caps over the ones seen before: a cap it leaves out stays, and a cap seen before gains only widened (`via`) entries */
function stickyCaps(seen: ScopeCaps, next: ScopeCaps): ScopeCaps {
  const plain = (entry: ScopeEntry) => entry.via === undefined
  const caps = next.caps.map((cap) => {
    const old = seen.caps.find((had) => had.id === cap.id)
    return old
      ? { ...cap, sels: cap.sels.filter((entry) => !plain(entry) || old.sels.some((had) => plain(had) && had.sel === entry.sel && had.group === entry.group)) }
      : cap
  })
  for (const old of seen.caps) if (!next.caps.some((cap) => cap.id === old.id)) caps.push(old)
  return { caps, allow: next.allow }
}

/** whether `next` drops a cap of `seen` or gives one of them a plain entry: what {@link stickyCaps} would not take without a new incarnation */
function loosens(seen: MirrorCaps, next: MirrorCaps): boolean {
  const plain = (entry: ScopeEntry) => entry.via === undefined
  return seen.caps.some((old) => {
    const cap = next.caps.find((c) => c.id === old.id)
    return !cap || cap.sels.some((entry) => plain(entry) && !old.sels.some((had) => plain(had) && had.sel === entry.sel && had.group === entry.group))
  })
}

const bad = (what: string) => new RelayError("invalid_params", `an endpoint's ${what} is not valid`)
const isRecord = (value: unknown): value is Record<string, unknown> => !!value && typeof value === "object" && !Array.isArray(value)

function shortText(value: unknown, what: string, max = 128): string {
  if (typeof value !== "string" || !value || value.length > max) throw bad(what)
  return value
}

function parseSelectors(value: unknown, what: string): string[] {
  if (!Array.isArray(value) || value.length > 64 || value.some((sel) => !validSelector(sel))) throw bad(what)
  return value as string[]
}

function parseEntries(value: unknown): ScopeEntry[] {
  if (!Array.isArray(value) || value.length > 64) throw bad("caps")
  return value.map((entry) => {
    if (!isRecord(entry) || !validSelector(entry.sel)) throw bad("caps")
    return {
      sel: entry.sel as string,
      ...(entry.via === undefined ? {} : { via: shortText(entry.via, "caps") }),
      ...(entry.group === undefined ? {} : { group: shortText(entry.group, "caps") }),
      ...(entry.base === true ? { base: true as const } : {}),
      ...(entry.member === true ? { member: true as const } : {}),
    }
  })
}

/** the scope fields of an agent's view, checked; a field left out stays undefined */
function parseScope(view: Partial<MirrorView>): ParsedScope {
  const out: ParsedScope = {}
  const given = (key: keyof MirrorView) => key in view && view[key] !== undefined
  if (given("tree")) out.tree = view.tree === null ? null : shortText(view.tree, "tree")
  if (given("parent_ep")) out.parent = view.parent_ep === null ? null : shortText(view.parent_ep, "parent_ep")
  if (given("depth")) {
    if (view.depth !== null && (!Number.isInteger(view.depth) || (view.depth as number) < 0 || (view.depth as number) > 1000)) throw bad("depth")
    out.depth = view.depth ?? null
  }
  if (given("parent_addr")) {
    const key = view.parent_addr
    if (key !== null && (typeof key !== "string" || !REMOTE.test(key) || !MACHINE_NAME.test(machinePart(key)) || !validHandle(handlePart(key))))
      throw bad("parent_addr")
    out.parentAddr = key ?? null
  }
  if (given("rules")) {
    if (view.rules !== null && !isRecord(view.rules)) throw bad("rules")
    const rules = view.rules as Record<string, unknown> | null
    out.rules = rules
      ? {
          ...(rules.in === undefined ? {} : { in: parseSelectors(rules.in, "rules") }),
          ...(rules.out === undefined ? {} : { out: parseSelectors(rules.out, "rules") }),
        }
      : null
  }
  if (given("caps")) {
    if (view.caps === null) out.caps = null
    else {
      const caps = view.caps as unknown
      if (!isRecord(caps) || !Array.isArray(caps.caps) || caps.caps.length > 64 || (caps.allow !== undefined && !isRecord(caps.allow))) throw bad("caps")
      const allow = Object.entries((caps.allow ?? {}) as Record<string, unknown>)
      if (allow.length > 64) throw bad("caps")
      out.caps = {
        caps: caps.caps.map((cap: unknown) => {
          if (!isRecord(cap) || (cap.dir !== "in" && cap.dir !== "out")) throw bad("caps")
          return { id: shortText(cap.id, "caps"), dir: cap.dir as ScopeDirection, by: shortText(cap.by, "caps"), sels: parseEntries(cap.sels) }
        }),
        allow: Object.fromEntries(allow.map(([key, list]) => [shortText(key, "caps"), parseEntries(list)])),
      }
    }
  }
  if (new TextEncoder().encode(JSON.stringify([out.rules ?? null, out.caps ?? null])).length > SCOPE_BYTES)
    throw new RelayError("too_large", `an endpoint's rules and caps are more than ${SCOPE_BYTES} bytes`)
  if (given("title"))
    out.title = view.title === null ? null : cleanText(typeof view.title === "string" ? view.title.replace(/\s+/g, " ") : view.title, "title", 64) || null
  if (given("wake"))
    out.wake =
      typeof view.wake === "string" && view.wake !== "none" && (WAKES.includes(view.wake as Wake) || HOOK_WAKE.test(view.wake)) ? (view.wake as Wake) : null
  if (given("incarnation")) {
    if (view.incarnation !== null && (typeof view.incarnation !== "string" || !INCARNATION.test(view.incarnation))) throw bad("incarnation")
    out.incarnation = view.incarnation ?? null
  }
  return out
}
