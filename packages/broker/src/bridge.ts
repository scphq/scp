import { createHash } from "node:crypto"
import { accessSync, constants, statSync } from "node:fs"
import { delimiter, isAbsolute, join } from "node:path"
import {
  ACCOUNT_HANDLE,
  type ActivityRow,
  type EndpointView,
  type Envelope,
  ERROR_CODES,
  findSecret,
  jitterMs,
  LIMITS,
  matches,
  newId,
  OUTBOX_WARNING,
  PROTOCOL,
  randomHex,
  ROLLOUT_CLOSE,
  ROLLOUT_DEFAULTS,
  RelayError,
  SendTargetMiss,
  type RolloutNotice,
  type RolloutStatus,
  type Selector,
  type SendParams,
  rolloutNotice,
  rolloutStatus,
  rolloutUrl,
  type SendResult,
  XLIMITS,
  type XListed,
} from "@scp-dev/core"
import { endpointParts, type FederatedCore, type LOCAL_EVENT_KINDS, LOCAL_EVENTS, type RemoteView, SYNC_ENDPOINTS, SyncTracker, syncPart } from "@scp-dev/hub"
import { type ObjectiveErrorData, type ObjectiveRoute, relayError, requireOrgPart } from "./obj-route"
import type { Outbox, OutboxEntry } from "./outbox"

export type ChatStatus = "starting" | "ready" | "stop" | "unknown"

type LocalSource = ReturnType<FederatedCore["objLocalSource"]>
type ChatReport = { rev: string; harness: string; modes: string[] }
type SourceCheck = () => LocalSource

const HEADLESS = new Set(["codex", "agy", "grok", "pi", "opencode", "muse"])

function launcherAvailable(program: string | undefined): boolean {
  if (!program) return false
  const paths = program.includes("/") ? [program] : (process.env.PATH ?? "").split(delimiter).map((dir) => join(dir, program))
  return paths.some((path) => {
    try {
      accessSync(path, constants.X_OK)
      return statSync(path).isFile()
    } catch {
      return false
    }
  })
}

function history(path: string | null): string | null {
  if (!path || !isAbsolute(path)) return null
  try {
    accessSync(path, constants.R_OK)
    const file = statSync(path, { bigint: true })
    return file.isFile() && file.size > 0n ? `${file.dev}:${file.ino}` : null
  } catch {
    return null
  }
}

/** One agreement, valid only for the lifetime of its socket. */
export interface ChatLink {
  hub: string
  account: string
  machine: string
  sync(chats: { chat: string; endpoint: string }[]): Promise<ChatStatus[]>
}

/** what the broker gives the bridge: waking local waiters, telling local watchers, the local policy's state */
export interface BridgeHooks {
  /** a local endpoint got a message */
  wake(endpoint: string): void
  /** a fleet event for local watchers only; never forwarded back */
  fleet(event: Record<string, unknown>): void
  /** loads the local policy; a reason when it is unusable */
  policyError(): string | null
  /** the hub asks this machine to start a side chat of one of its endpoints (SPEC 21.10) */
  objChat?(params: Record<string, unknown>, check?: SourceCheck): void
  /** a hub chat that ended: its launcher stops */
  objChatEnd?(params: Record<string, unknown>): void
  reconcileChats?(link: ChatLink): Promise<void>
  log?(line: string): void
}

export interface BridgeConfig {
  /** the hub's https origin, from the caller; the socket is <origin>/v1/relay/ws */
  url: string
  /** the account's bearer credential for the hub, opaque to the broker; null keeps the bridge down and says why in status() */
  token: string | null
  /** why there is no credential, for status() */
  tokenError?: string | undefined
  /** reads the credential again before each reconnect, so an expired or replaced one is picked up */
  credentials?: (() => Promise<string | null>) | undefined
  machine: string
  /** which local endpoints are mirrored to the hub (default ["*"]) */
  mirror?: Selector[] | undefined
  /** drop cwd, status notes and activity summaries from what is mirrored */
  redact?: boolean | undefined
  /** let messages marked private leave this machine */
  privateOk?: boolean | undefined
  /** report metadata of deliveries made on this machine to the hub, never bodies (default true) */
  mirrorLocal?: boolean | undefined
  /** how often reported local deliveries are sent, batched (default 1 s) */
  localFlushMs?: number | undefined
  /** a WebSocket constructor (tests) */
  webSocket?: WebSocketWithHeaders | undefined
  /** reconnect backoff bounds (default 1 s to 60 s) */
  backoff?: { minMs: number; maxMs: number } | undefined
  /** how often a bridge the hub turned away tries again (default 300 s) */
  parkedMs?: number | undefined
  /** how long a forward cut off by a dropped connection waits for the next one (default 30 s) */
  forwardWaitMs?: number | undefined
  /** the wait before a failed inject is tried again, doubling for each later try (default 1 s) */
  injectBackoffMs?: number | undefined
  /** how long a request waits for the hub's answer; a hub silent this long has its socket closed and linked again (default 15 s) */
  replyTimeoutMs?: number | undefined
  /** reads the hub's rollout status (tests) */
  fetch?: ((url: string, init: { signal: AbortSignal }) => Promise<Response>) | undefined
}

export interface BridgeOptions extends BridgeConfig {
  core: FederatedCore
  chatCommand?: string[] | undefined
  grantRetryMs?: number | undefined
  onRemote: BridgeHooks
  /** where forwards wait while the hub is updating; without it they are refused unavailable then too */
  outbox?: Outbox | undefined
  now?: (() => number) | undefined
  /** how often expire() looks at the rows, EXPIRE_EVERY_MS by default */
  expireEveryMs?: number | undefined
}

/** how long after its last activity a historic agent that a message can still wake is mirrored */
export const WAKEABLE_MIRROR_MS = 86_400_000

/** how often the bridge looks for rows whose reachability changed with time alone */
export const EXPIRE_EVERY_MS = 60_000

/** what a peer can still reach: a human, a live agent, one active within historicAfterS, or one a message wakes that was active within a day */
export function reachable(view: EndpointView, now: number, dayOnly = false): boolean {
  if (view.kind !== "agent" || view.presence === "online" || view.presence === "idle" || (!dayOnly && view.historic !== true)) return true
  const wakeable = view.presence === "hibernated" || view.revivable === true || (view.wake ?? "none") !== "none"
  return (view.historic !== true || wakeable) && typeof view.active_at === "string" && Date.parse(view.active_at) >= now - WAKEABLE_MIRROR_MS
}

/** `updating`: the hub is rolling out an update and the bridge links again once it is done; `parked`: the hub turned it away and it tries again every parkedMs (SPEC section 14.2) */
export type BridgeState = "linked" | "connecting" | "updating" | "parked"

export interface BridgeStatus {
  enabled: true
  machine: string
  /** the account handle the hub reported, which every machine of the account renders under; null before the first hello */
  account: string | null
  url: string
  connected: boolean
  state: BridgeState
  rollout: { id: string; since: string } | null
  last_error: string | null
  since: string
}

export type LauncherOrigin = { link: ChatLink; verify?: () => void }
type ObjectiveOrigin = { tty?: boolean; narrow?: boolean; launcher?: LauncherOrigin; verify?: () => void }

/** Returns a way to restore the hold if every attempt definitely failed. */
type BeforeForward = () => () => void

export interface Bridge {
  /** a send whose recipients are all on other machines, on behalf of the local endpoint `from` */
  forward(from: string, params: SendParams, origin?: { tty?: boolean }, beforeSend?: BeforeForward): Promise<SendResult>
  /** a local endpoint was claimed, let go or changed its status: mirrored as a delta */
  changed(endpoint: string): void
  sourceChanged?(view: EndpointView): void
  /** mirrors these endpoints now and resolves true once the hub took the delta, false when it did not or none is mirrored */
  mirrorNow?(endpoints: string[]): Promise<boolean>
  /** rows whose reachability changed with time alone go out as deltas; runs at most once per `expireEveryMs` */
  expire?(): void
  /** rules, caps, groups or a title changed, which can touch several endpoints: every mirrored endpoint is sent again */
  resync(): void
  /** a local endpoint took another handle: the hub renames its mirror in place, keeping what queued for it */
  renamed(endpoint: string, was: string): void
  /** a local endpoint's activity, posted to the hub */
  activity(endpoint: string, row: ActivityRow): void
  /** a delivery between endpoints of this machine: its metadata is reported to the hub in the next batch */
  local?(event: LocalDelivery): void
  /** the endpoints of other accounts this account's contacts let it reach */
  contacts(): Promise<XListed[]>
  /** whether the hub serves global topics */
  topics?(): boolean
  /** a method on a global topic, on behalf of the local endpoint `from` */
  topicForward?(from: string, method: string, params: Record<string, unknown>, origin?: { tty?: boolean; narrow?: boolean }): Promise<unknown>
  /** whether the hub serves objectives */
  objectives?(): boolean
  objectiveRoute?(): ObjectiveRoute | null
  chatSync?(): ChatLink | null
  /** an `obj_*` call on the org's spaces, sent to the hub as `from` */
  objForward?(from: string, method: string, params: Record<string, unknown>, origin?: ObjectiveOrigin): Promise<unknown>
  /** sets (or with a null url clears) the URL the hub calls to wake this machine; the secret signs those calls and is never shown again */
  machineWake?(params: { url: string | null; secret?: string }): Promise<{ set: boolean }>
  status(): BridgeStatus
  /** reads the credential again and reconnects now, also after the hub revoked or replaced this bridge */
  relink(): void
  stop(): Promise<void>
}

/** a delivery the broker made on its own machine, by local endpoint ids */
export interface LocalDelivery {
  id: string
  thread: string
  kind: (typeof LOCAL_EVENT_KINDS)[number]
  from: string
  to: string[]
  at: number
}

/** the endpoints one mirrorNow frame carries */
const MIRROR_NOW_BATCH = 32

/** local deliveries waiting for the next batch; past this, new ones are dropped until it is sent */
const LOCAL_BUFFER = 1000

const idHash = (id: string): string => createHash("sha256").update(id).digest("hex").slice(0, 32)

/** a WebSocket constructor that takes request headers, as Bun's and Node's do */
export type WebSocketWithHeaders = new (url: string, options: { headers: Record<string, string> }) => WebSocket

type Pending = { socket: WebSocket; method: string; resolve: (value: unknown) => void; reject: (error: Error) => void }
class LostReply extends RelayError {}

type Frame = {
  id?: number
  method?: string
  params?: unknown
  result?: unknown
  error?: { code?: number; message: string; data?: ObjectiveErrorData }
}

function definiteRefusal({ code, message, data }: NonNullable<Frame["error"]>): boolean {
  if (message === "internal error" || (code !== -32000 && code !== -32601 && code !== -32602)) return false
  return data?.code !== undefined && (ERROR_CODES.includes(data.code) || data.code === "not_live")
}

const CONNECT_TIMEOUT_MS = 15_000
/** how long a read of the rollout status may take */
const STATUS_TIMEOUT_MS = 5000
/** closes after which a link that was up asks the hub whether it is updating */
const ABNORMAL_CLOSES = new Set([1001, 1006, 1012])
/** an inject that throws this many times in a row is rejected to the hub as a dead letter */
const DEAD_LETTER_ATTEMPTS = 3

/** whether a send goes to other machines: all recipients remote, or none; a mixed list is refused */
export function remoteSend(core: FederatedCore, to: unknown): boolean {
  const targets = Array.isArray(to) ? to : [to]
  const remote = targets.filter((address) => core.isRemote(address)).length
  if (remote && remote !== targets.length)
    throw new RelayError("invalid_params", "a message goes to endpoints on this machine or on other machines, not both; send it twice")
  return remote > 0
}

/** `<origin>/v1/relay/ws` with ws or wss */
export function relaySocketUrl(origin: string): string {
  const url = new URL("/v1/relay/ws", origin)
  url.protocol = url.protocol === "https:" ? "wss:" : "ws:"
  return url.toString()
}

/** the broker's link to the hub: mirrors local endpoints, forwards remote sends, injects deliveries */
export function startBridge(options: BridgeOptions): Bridge {
  const { core, onRemote: hooks, machine } = options
  const selectors = options.mirror ?? ["*"]
  const minMs = options.backoff?.minMs ?? 1000
  const maxMs = options.backoff?.maxMs ?? 60_000
  const parkedMs = options.parkedMs ?? 300_000
  const forwardWaitMs = options.forwardWaitMs ?? 30_000
  const now = options.now ?? Date.now
  const injectBackoffMs = options.injectBackoffMs ?? 1000
  const replyTimeoutMs = options.replyTimeoutMs ?? 15_000
  const Socket = options.webSocket ?? (WebSocket as unknown as WebSocketWithHeaders)
  const writeLog = hooks.log ?? console.error
  const log = (message: string) => {
    const at = new Date().toISOString()
    const lines = message.split(/\r?\n/)
    if (lines.at(-1) === "") lines.pop()
    for (const line of lines) writeLog(`${at} ${line}`)
  }

  let token = options.token
  let ws: WebSocket | null = null
  let connected = false
  /** hello went through on the current socket: deltas may go out */
  let ready = false
  /** the hub turned this bridge away: it tries again every parkedMs, keeping that state message until it links */
  let parked = false
  /** replaced by a newer bridge: its hellos say `yield`, so they bind only while no other bridge holds the machine */
  let yielding = false
  /** a relink came while an attempt was under way: once it ends, the next one starts at once */
  let relinked = false
  let credentialError: string | null = null
  let shutDown = false
  let lastError: string | null = options.token ? null : (options.tokenError ?? "no hub credential; the broker runs local-only")
  let since = new Date().toISOString()
  let attempt = 0
  let account: string | null = null
  let hubTopics = false
  type Sender = { handle: string; holder: string | null }
  type Mirror = { epoch: ObjectiveEpoch; pending: Promise<void> }
  type ObjectiveEpoch = {
    socket: WebSocket
    retryAt: number
    generation: number
    hub: string
    machine: string
    route: ObjectiveRoute | null
    parts: Set<string>
    binding: string | null
    published: boolean
    mirrors: Set<Promise<void>>
    senders: Map<string, Sender & { mirror: Promise<void> }>
    cancel: AbortController
    fail(error: unknown): void
  }
  let generation = 0
  let currentEpoch: ObjectiveEpoch | null = null
  let chatLink: ChatLink | null = null
  let chatSources = false
  const sourceInputs = new Map<string, string>()
  const reported = new Map<string, { key: string; report: ChatReport }>()
  const sourceRetries = new Set<() => void>()
  const grantKey = `grant_maps:${JSON.stringify([options.url, machine])}`
  let grantBinding: string | null = null
  let grantRunning = false
  const grantRetry = Math.max(10, options.grantRetryMs ?? 1000)
  const grantLink = {
    target: core.objState(grantKey) || null,
    redact: !!options.redact,
    connected: () => grantBinding !== null && connected && ws?.readyState === 1,
    drain: () => void drainGrants().catch((error) => log(`relay bridge: grant mapping failed: ${String(error)}`)),
  }
  core.objBridge = grantLink
  const grantTimer = setInterval(grantLink.drain, options.grantRetryMs === undefined ? 5000 : Math.min(5000, grantRetry))
  grantTimer.unref?.()
  let revokedReason: string | null = null
  let retryTimer: ReturnType<typeof setTimeout> | undefined
  let nextId = 1
  const pending = new Map<number, Pending>()
  let waitingForLink: (() => void)[] = []
  let deliveries: Promise<void> = Promise.resolve()
  let ackedMax = 0
  const inflight = new Set<number>()
  const injectFailures = new Map<number, number>()
  const fromHub = new WeakMap<Error, "refused" | "unknown">()
  const mirrorLocal = options.mirrorLocal !== false
  const localFlushMs = options.localFlushMs ?? 1000
  let localQueue: object[] = []
  /** handles of this machine the hub may show reachable on this link: the last full mirror's reachable rows and later deltas */
  let known = new Set<string>()
  /** First mirrored handles, kept through an outage until the full mirror is acknowledged. */
  const renameKey = `renames:${grantKey}`
  type OfflineRenames = { account: string; target: string; handles: Record<string, string> }
  let offlineRenames: OfflineRenames | null = JSON.parse(core.objState(renameKey) || "null")
  let dayOnly = false
  let historyFallbackCap: number | undefined
  /** the other machines' full lists the hub is sending in parts */
  const syncs = new SyncTracker()
  let localTimer: ReturnType<typeof setTimeout> | undefined
  /** the hub is updating: no link attempts until its rollout is done, `until` passed, or a relink */
  let updating: { notice: RolloutNotice; since: string; until: number } | null = null
  /** the last rollout notification and the socket it came on */
  let told: { socket: WebSocket; notice: RolloutNotice } | null = null
  /** the bridge itself closed this socket because the hub stopped answering */
  let hungUp: WebSocket | null = null
  let rolloutTimer: ReturnType<typeof setTimeout> | undefined
  /** the outbox is being sent: new forwards wait for it, so they cannot overtake it */
  let flushing: Promise<void> | null = null
  let flushTimer: ReturnType<typeof setTimeout> | undefined
  const outbox = options.outbox
  const read = options.fetch ?? ((url: string, init: { signal: AbortSignal }) => fetch(url, init))

  const setState = (up: boolean, error: string | null) => {
    if (up !== connected || error !== lastError) {
      since = new Date().toISOString()
      log(up ? `relay bridge: linked to ${options.url} as machine ${machine}` : `relay bridge: not linked to the hub: ${error ?? "stopped"}`)
    }
    connected = up
    lastError = error
  }

  /** an attempt failed; a parked link keeps the refusal that parked it as its state */
  const down = (error: string, park: boolean) => {
    if (parked) return
    parked = park
    setState(false, error)
  }

  function open(epoch: ObjectiveEpoch): boolean {
    return currentEpoch === epoch && epoch.socket === ws && ws.readyState === 1 && !shutDown
  }

  function liveRoute(): ObjectiveRoute | null {
    const epoch = currentEpoch
    if (!epoch?.published || !open(epoch) || !connected || !ready || revokedReason !== null) return null
    if (epoch.hub !== options.url || epoch.machine !== machine || epoch.route?.account !== account || epoch.binding !== grantBinding) return null
    return epoch.route
  }

  function disconnect() {
    connected = false
    invalidateRoute(currentEpoch)
  }

  function invalidateRoute(epoch: ObjectiveEpoch | null) {
    if (!epoch || currentEpoch !== epoch) return
    currentEpoch = null
    epoch.published = false
    epoch.parts.clear()
    epoch.binding = null
    epoch.mirrors.clear()
    epoch.senders.clear()
    grantBinding = null
    chatLink = null
    chatSources = false
    sourceInputs.clear()
    reported.clear()
    ready = false
    epoch.cancel.abort()
    for (const [id, waiter] of pending) {
      if (waiter.socket !== epoch.socket) continue
      pending.delete(id)
      waiter.reject(unavailable(LostReply))
    }
  }

  /** a request whose answer may take `waitMs` past the usual reply timeout before the hub counts as gone */
  function request<T>(method: string, params: object = {}, waitMs = 0, epoch = currentEpoch): Promise<T> {
    if (!epoch || !open(epoch)) return Promise.reject(unavailable())
    const { socket } = epoch
    const id = nextId++
    return new Promise<T>((resolve, reject) => {
      const timer = setTimeout(() => {
        if (!pending.delete(id)) return
        reject(new LostReply("unavailable", `the hub did not answer ${method} within ${replyTimeoutMs / 1000} s`))
        if (currentEpoch === epoch) {
          hungUp = socket
          disconnect()
          socket.close(1000, "the hub stopped answering")
        }
      }, replyTimeoutMs + waitMs)
      pending.set(id, {
        socket,
        method,
        resolve: (value) => {
          clearTimeout(timer)
          resolve(value as T)
        },
        reject: (error) => {
          clearTimeout(timer)
          reject(error)
        },
      })
      try {
        const text = JSON.stringify({ jsonrpc: "2.0", id, method, params })
        if (!open(epoch)) throw unavailable()
        socket.send(text)
      } catch (error) {
        clearTimeout(timer)
        pending.delete(id)
        reject(new RelayError("unavailable", `the hub connection failed (${error instanceof Error ? error.message : String(error)})`))
        epoch.fail(error)
      }
    })
  }

  function fireAndForget(method: string, params: object) {
    request(method, params).catch((error: unknown) => {
      if (!(error instanceof RelayError && error.code === "unavailable"))
        log(`relay bridge: ${method} failed: ${error instanceof Error ? error.message : String(error)}`)
    })
  }

  function connect() {
    if (shutDown || !token || ws) return
    let socket: WebSocket
    try {
      socket = new Socket(relaySocketUrl(options.url), { headers: { Authorization: `Bearer ${token}` } })
    } catch (error) {
      down(`cannot open the hub socket (${error instanceof Error ? error.message : String(error)})`, false)
      return retry()
    }
    ws = socket
    revokedReason = null
    let handshakeError: string | null = null
    let refused = false
    const epoch: ObjectiveEpoch = {
      socket,
      retryAt: 0,
      generation: ++generation,
      hub: options.url,
      machine,
      route: null,
      parts: new Set(),
      binding: null,
      published: false,
      mirrors: new Set(),
      senders: new Map(),
      cancel: new AbortController(),
      fail(error) {
        if (currentEpoch !== epoch) return
        const linked = epoch.published
        disconnect()
        const relay = error instanceof RelayError ? error : null
        const why = error instanceof Error ? error.message : String(error)
        if (linked) {
          handshakeError = `link failed: ${why}`
        } else if (relay && (relay.code === "unauthorized" || relay.code === "invalid_params")) {
          refused = true
          handshakeError = `the hub refused this bridge: ${relay.message}`
        } else if (relay?.code === "too_large") {
          handshakeError = `the hub refused this bridge for now, retrying: ${relay.message}`
        } else {
          handshakeError = `the handshake failed: ${why}`
        }
        socket.close(1000, linked ? "link failed" : "handshake failed")
      },
    }
    currentEpoch = epoch
    const timer = setTimeout(() => {
      if (socket.readyState !== 0 || currentEpoch !== epoch) return
      disconnect()
      socket.close()
    }, CONNECT_TIMEOUT_MS)
    socket.addEventListener("open", () => {
      clearTimeout(timer)
      if (open(epoch)) void handshake(epoch).catch(epoch.fail)
    })
    socket.addEventListener("message", (event) => {
      if (open(epoch)) onFrame(epoch, String((event as MessageEvent).data))
    })
    socket.addEventListener("error", () => {})
    socket.addEventListener("close", (event) => {
      clearTimeout(timer)
      if (ws !== socket) return
      const wasUp = connected
      disconnect()
      ws = null
      const close = event as CloseEvent
      const why = `${close.code}${close.reason ? ` ${close.reason}` : ""}`
      const notice = told?.socket === socket ? told.notice : null
      told = null
      if ((notice || close.code === ROLLOUT_CLOSE) && !parked) {
        if (relinked) {
          relinked = false
          yielding = false
          attempt = 0
          void reconnect()
          return
        }
        enterUpdating(notice ?? { ...ROLLOUT_DEFAULTS })
        return
      }
      const terminal = close.code === 1008 || close.code === 4000 || close.code === 4001 || refused
      const later = close.code === 1013 && !terminal && !parked && !relinked
      if (!terminal && !relinked && (updating || hungUp === socket || (wasUp && ABNORMAL_CLOSES.has(close.code)))) {
        const fallback = handshakeError ?? (wasUp ? `disconnected (${why})` : `cannot connect to ${options.url} (${why})`)
        void recheck(epoch.generation, () => {
          if (later) return retry(epoch.retryAt)
          down(fallback, false)
          retry()
        })
        return
      }
      if (later) return retry(epoch.retryAt)
      if (terminal) leaveUpdating()
      if (close.code === 1008) {
        down(`revoked or unauthorized: ${revokedReason ?? (close.reason || "the hub closed the bridge")}`, true)
      } else if (close.code === 4000) {
        yielding = true
        down(`replaced: ${close.reason || "another bridge connected for this machine"}`, true)
      } else if (close.code === 4001) {
        down(`the credential expired, reconnecting (${why})`, false)
      } else {
        down(handshakeError ?? (wasUp ? `disconnected (${why})` : `cannot connect to ${options.url} (${why})`), refused)
      }
      if (relinked) {
        relinked = false
        parked = false
        yielding = false
        attempt = 0
        void reconnect()
        return
      }
      retry()
    })
  }

  function retry(retryAt?: number) {
    if (shutDown) return
    const base = Math.min(maxMs, minMs * 2 ** Math.min(attempt, 16))
    attempt++
    let wait = parked ? parkedMs : base / 2 + Math.random() * (base / 2)
    if (retryAt !== undefined) {
      wait = Math.max(wait, 30_000 + jitterMs(30))
      const remaining = retryAt - now()
      if (remaining > wait) wait = remaining + jitterMs(5)
      wait = Math.ceil(wait)
      down(`the hub asked to retry later (1013), next attempt in ${wait / 1000}s`, false)
    }
    scheduleRetry(wait)
  }

  function scheduleRetry(wait: number) {
    // Longer delays overflow the signed 32-bit timer and fire immediately.
    const max = 2_147_483_647
    retryTimer = wait > max ? setTimeout(() => scheduleRetry(wait - max), max) : setTimeout(reconnect, wait)
  }

  async function reconnect() {
    if (options.credentials && !shutDown) {
      try {
        token = (await options.credentials()) ?? token
        credentialError = null
      } catch (error) {
        const why = error instanceof Error ? error.message : String(error)
        if (why !== credentialError) log(`relay bridge: the credential could not be read again: ${why}`)
        credentialError = why
      }
    }
    connect()
  }

  async function handshake(epoch: ObjectiveEpoch) {
    const hello = await request<{
      account: string
      machine?: unknown
      endpoints: RemoteView[]
      follow?: unknown
      others?: string[]
      capabilities?: unknown
      chat_sync?: unknown
      chat_sources?: unknown
      grant_maps?: { version?: unknown; binding?: unknown }
      limits?: { endpoints?: number | null }
    }>(
      "hello",
      {
        protocol: PROTOCOL,
        machine,
        bridge: true,
        parts: true,
        topics: true,
        objectives: true,
        chat_sync: true,
        chat_sources: true,
        ...(yielding ? { yield: true } : {}),
      },
      0,
      epoch,
    )
    if (!open(epoch)) return
    if (
      typeof hello.account !== "string" ||
      !ACCOUNT_HANDLE.test(hello.account) ||
      ["local", "me", machine].includes(hello.account) ||
      (hello.machine !== undefined && hello.machine !== machine)
    )
      throw new RelayError("unavailable", "the hub returned an invalid account or machine")
    account = hello.account
    const { parts } = epoch
    if (Array.isArray(hello.capabilities)) for (const part of hello.capabilities) if (typeof part === "string") parts.add(part)
    hubTopics = parts.has("topics")
    const objectives = parts.has("objectives")
    chatSources = objectives && hello.chat_sources === true && parts.has("objectives.chat")
    const maps = hello.grant_maps
    if (objectives && maps?.version === 1) {
      if (typeof maps.binding === "string" && /^b_[a-f0-9]{32}$/.test(maps.binding)) epoch.binding = maps.binding
      else parts.delete("objectives.reviews")
    }
    grantBinding = epoch.binding
    epoch.route = Object.freeze({ account, has: (part: string) => parts.has(part) })
    if (objectives && hello.chat_sync === true) {
      chatLink = {
        hub: epoch.hub,
        account,
        machine,
        async sync(chats) {
          if (!open(epoch)) throw unavailable()
          const result = await request<{ states?: unknown }>("obj_chat_sync", { chats }, 0, epoch)
          const states = result?.states
          if (
            !open(epoch) ||
            !Array.isArray(states) ||
            states.length !== chats.length ||
            !states.every((s) => s === "starting" || s === "ready" || s === "stop" || s === "unknown")
          )
            throw new RelayError("unavailable", "chat confirmation unavailable")
          return states
        },
      }
    }
    grantLink.target = grantBinding ? JSON.stringify([grantKey, account, grantBinding]) : null
    if (grantLink.target) core.objState(grantKey, grantLink.target)
    core.objGrantReconnect()
    core.setAliases([account])
    core.setOthers(account, Array.isArray(hello.others) ? hello.others.filter((name): name is string => typeof name === "string") : [])
    ready = true
    const cap = hello.limits?.endpoints ?? Infinity
    dayOnly = historyFallbackCap !== undefined && cap <= historyFallbackCap
    known = new Set()
    const follow = Array.isArray(hello.follow) ? hello.follow.filter((name): name is string => typeof name === "string") : []
    applyRemote(hello.endpoints, true, new Set(follow))
    linkPending(false)
    const renames =
      offlineRenames?.account === account && (!grantLink.target || offlineRenames.target === grantLink.target) ? offlineRenames.handles : undefined
    const limit = Math.min(cap, SYNC_ENDPOINTS)
    await trackMirror(epoch, async (mirror) => {
      try {
        await sendFull(mirror, limit, renames)
      } catch (error) {
        if (!open(epoch)) return
        if (dayOnly || !(error instanceof RelayError && error.code === "too_large" && error.message.includes(" endpoints") && core.extendedHistory)) throw error
        dayOnly = true
        known.clear()
        if (historyFallbackCap === undefined) log(`relay bridge: limiting mirror history to one day until the endpoint limit increases: ${error.message}`)
        historyFallbackCap = cap
        await sendFull(mirror, limit, renames)
      }
    })
    if (!open(epoch)) return
    for (const retry of [...sourceRetries]) retry()
    if (offlineRenames) {
      core.objState(renameKey, "")
      offlineRenames = null
    }
    if (chatLink) await hooks.reconcileChats?.(chatLink)
    if (!open(epoch)) return
    await request("watch", {}, 0, epoch)
    if (!open(epoch)) return
    await request("subscribe", { after: cursor() }, 0, epoch)
    if (!open(epoch)) return
    if (epoch.mirrors.size) {
      await waitOnEpoch(epoch, Promise.all(epoch.mirrors), Date.now() + replyTimeoutMs)
      if (!open(epoch)) return
    }
    attempt = 0
    leaveUpdating()
    parked = false
    yielding = false
    relinked = false
    epoch.published = true
    setState(true, null)
    grantLink.drain()
    for (const fn of waitingForLink.splice(0)) fn()
    void flush()
  }

  /** the hub said it is updating: the bridge waits on `notice`, logging the change once, not each check */
  function enterUpdating(notice: RolloutNotice) {
    disconnect()
    clearTimeout(retryTimer)
    clearTimeout(rolloutTimer)
    if (shutDown) return
    const fresh = !updating || updating.notice.id !== notice.id
    updating = { notice, since: fresh || !updating ? new Date().toISOString() : updating.since, until: Date.now() + notice.wait_s * 1000 }
    lastError = null
    if (fresh) {
      since = updating.since
      log(`relay bridge: hub updating (rollout ${notice.id || "unnamed"}), reconnecting when it's done`)
    }
    schedulePoll()
  }

  function leaveUpdating() {
    updating = null
    clearTimeout(rolloutTimer)
  }

  /** the rollout status: null when it could not be read, `gone` when the hub serves none */
  async function readStatus(): Promise<RolloutStatus | "gone" | null> {
    try {
      const response = await read(rolloutUrl(options.url), { signal: AbortSignal.timeout(STATUS_TIMEOUT_MS) })
      if (response.status === 404) return "gone"
      if (!response.ok) return null
      return rolloutStatus(await response.json())
    } catch {
      return null
    }
  }

  /** after a drop that may be a rollout, or a failed link while updating: one status read decides between waiting and the backoff */
  async function recheck(lost: number, otherwise: () => void) {
    const status = await readStatus()
    if (shutDown || ws || generation !== lost) return
    if (!parked && status && status !== "gone" && status.state === "updating") {
      enterUpdating({ id: status.id, wait_s: status.wait_s, poll_s: status.poll_s, jitter_s: status.jitter_s })
      return
    }
    leaveUpdating()
    otherwise()
  }

  async function poll() {
    const waiting = updating
    if (!waiting || shutDown || ws) return
    expireOutbox()
    if (Date.now() >= waiting.until) return relinkSoon()
    const status = await readStatus()
    if (updating !== waiting || ws) return
    const done = status === "gone" || (status !== null && (status.state !== "updating" || (waiting.notice.id !== "" && status.id !== waiting.notice.id)))
    if (done) return relinkSoon()
    if (status && waiting.notice.id === "") waiting.notice = { ...waiting.notice, id: status.id }
    schedulePoll()
  }

  /** the next status read: after `poll_s`, or when the wait ends if that is sooner */
  function schedulePoll() {
    if (!updating) return
    clearTimeout(rolloutTimer)
    const left = Math.max(0, updating.until - Date.now())
    rolloutTimer = setTimeout(() => void poll(), Math.min(updating.notice.poll_s * 1000, left))
  }

  /** the wait is over: link again after a random share of the hub's spread */
  function relinkSoon() {
    if (!updating) return
    clearTimeout(rolloutTimer)
    rolloutTimer = setTimeout(() => {
      attempt = 0
      void reconnect()
    }, jitterMs(updating.notice.jitter_s))
  }

  /**
   * the other machines' endpoints, grouped by machine; with `full`, a known machine the hub no longer lists was released and its rows go,
   * as do rows mirrored under this machine's own name from before it was renamed back to it
   */
  function applyRemote(views: RemoteView[], full: boolean, follow: ReadonlySet<string> = new Set()) {
    const byMachine = new Map<string, RemoteView[]>()
    for (const view of views) {
      if (view.machine === machine) continue
      const list = byMachine.get(view.machine)
      if (list) list.push(view)
      else byMachine.set(view.machine, [view])
    }
    if (full) {
      core.dropMachine(machine)
      for (const name of new Set(core.remoteViews().map((view) => view.machine)))
        if (!name.startsWith("@") && name !== account && !byMachine.has(name) && !follow.has(name)) core.dropMachine(name)
    }
    for (const [name, list] of byMachine) {
      try {
        core.mirror(name, list, { full, views: Infinity })
      } catch (error) {
        log(`relay bridge: the endpoints of ${name} were not applied: ${error instanceof Error ? error.message : String(error)}`)
      }
    }
  }

  /**
   * one `endpoints` notification of another machine. A list in parts applies each part as a delta, and its last part, when every part came
   * in order, marks offline what the whole list left out; a list of one frame applies whatever its size
   */
  function applyEndpoints(name: string, endpoints: unknown, full: boolean, sync: unknown) {
    const part = syncPart(sync)
    if (!part) return core.mirror(name, endpoints, { full, views: Infinity })
    const taken = syncs.take(name, part)
    core.mirror(name, endpoints, { full: taken.closing, ...(taken.seen ? { seen: taken.seen } : {}) })
    taken.commit()
  }

  /** the claims' pending links under a parent on another machine, tried again once its endpoints arrived; with `sync`, a link goes out at once */
  function linkPending(sync: boolean) {
    let result: ReturnType<FederatedCore["retryUnder"]>
    try {
      result = core.retryUnder()
    } catch (error) {
      return log(`relay bridge: pending links were not tried: ${error instanceof Error ? error.message : String(error)}`)
    }
    for (const { address, parent } of result.linked) log(`relay bridge: ${address} linked under ${parent}`)
    for (const { address, pending } of result.refused)
      log(`relay bridge: ${address} is still not linked under ${pending.under} (${pending.code}: ${pending.message})`)
    if (sync && result.linked.length) resync()
  }

  /** A multi-frame mirror stays pending across the gaps between sequential requests. */
  async function trackMirror<T>(epoch: ObjectiveEpoch, send: (mirror: Mirror) => Promise<T>): Promise<T> {
    if (!open(epoch)) throw unavailable()
    let done!: () => void
    const pending = new Promise<void>((resolve) => {
      done = resolve
    })
    epoch.mirrors.add(pending)
    try {
      return await send({ epoch, pending })
    } catch (error) {
      epoch.fail(error)
      throw error
    } finally {
      epoch.mirrors.delete(pending)
      done()
    }
  }

  function waitOnEpoch(epoch: ObjectiveEpoch, work: Promise<unknown>, deadline?: number): Promise<void> {
    if (!open(epoch) || (deadline !== undefined && deadline <= Date.now())) return Promise.reject(unavailable())
    return new Promise<void>((resolve, reject) => {
      const { signal } = epoch.cancel
      const finish = (error?: unknown) => {
        signal.removeEventListener("abort", cancel)
        clearTimeout(timer)
        if (error) reject(error)
        else resolve()
      }
      const cancel = () => finish(unavailable())
      const timer = deadline === undefined ? undefined : setTimeout(cancel, deadline - Date.now())
      signal.addEventListener("abort", cancel)
      work.then(() => finish(), finish)
    })
  }

  function mirrored(view: EndpointView): boolean {
    if (view.kind === "system" || core.machineOf(view.id) !== null) return false
    const subject = {
      handle: view.kind === "human" ? "" : handleIn(view.address),
      harness: view.harness,
      kind: view.kind,
      labels: view.labels,
    }
    return selectors.some((selector) => matches(selector, subject))
  }

  function sourceInput(view: EndpointView, incarnation: string | null | undefined) {
    if (!incarnation || incarnation.indexOf(".") < 1) return null
    const local = core.objLocalSource(view.id, true)
    if (!local?.harness) return null
    const { harness, session, cwd, transcript, revived } = local
    const key = JSON.stringify([incarnation, handleIn(view.address), harness, session, revived, cwd, transcript])
    return { key, local, harness }
  }

  function resolveSource(input: ReturnType<typeof sourceInput>) {
    if (!input) return null
    const { local, harness } = input
    const { session, cwd, transcript } = local
    const claude = harness === "claude" || harness.startsWith("claude-")
    if (!claude && !HEADLESS.has(harness)) return null
    const file = history(transcript)
    const modes = [...(claude && session ? ["fork"] : []), ...(file ? ["seeded"] : [])]
    if (!modes.length || !launcherAvailable(options.chatCommand?.[0])) return null
    if (cwd !== null) {
      try {
        accessSync(cwd, constants.X_OK)
        if (!statSync(cwd).isDirectory()) return null
      } catch {
        return null
      }
    }
    const key = JSON.stringify([input.key, file, modes])
    return { key, harness, modes, local }
  }

  function chatReport(view: EndpointView, incarnation: string | null | undefined): ChatReport | null {
    const input = sourceInput(view, incarnation)
    if (input) sourceInputs.set(view.id, input.key)
    else sourceInputs.delete(view.id)
    const source = resolveSource(input)
    if (!source) {
      reported.delete(view.id)
      return null
    }
    const old = reported.get(view.id)
    if (old?.key === source.key) return old.report
    const report = { rev: randomHex(16), harness: source.harness, modes: source.modes }
    reported.set(view.id, { key: source.key, report })
    return report
  }

  function sourceChanged(view: EndpointView, refresh = false) {
    const epoch = currentEpoch
    if (!ready || !epoch || !chatSources || view.kind !== "agent") return
    if (!mirrored(view)) {
      if (reported.has(view.id)) resync()
      return
    }
    const at = now()
    const input = reachable(view, at, dayOnly) ? sourceInput(view, core.mirrorScope(view.id).incarnation) : null
    if (!refresh && sourceInputs.get(view.id) === input?.key) return
    if (reported.get(view.id)?.key !== resolveSource(input)?.key) send(epoch, view, at)
    else if (input) sourceInputs.set(view.id, input.key)
    else sourceInputs.delete(view.id)
  }

  /** A failed launch can outlive its socket. Keep the token only for a bounded retry to the same owner. */
  function sourceFailed(owner: string | null, binding: string | null, params: Record<string, unknown>) {
    const state = { chat: params.chat, state: "failed", reason: "chat source changed", token: params.token }
    const handle = typeof params.endpoint === "string" ? handleIn(params.endpoint) : ""
    const until = performance.now() + 60_000
    let delay = 1000
    let timer: ReturnType<typeof setTimeout>
    const retry = async () => {
      clearTimeout(timer)
      sourceRetries.delete(retry)
      if (shutDown || performance.now() >= until) return
      if (ready && currentEpoch?.parts.has("objectives")) {
        if (owner !== account || (binding && binding !== grantBinding)) return
        try {
          const from = handleOf(core.humanId()) ?? handle
          await request("obj_forward", { from, method: "obj_chat_state", params: state })
          return
        } catch (e) {
          if (!(e instanceof RelayError) || (e.code !== "unavailable" && e.code !== "rate_limited")) return
        }
      }
      if (shutDown || performance.now() >= until) return
      sourceRetries.add(retry)
      timer = setTimeout(retry, Math.min(delay, until - performance.now()))
      timer.unref()
      delay = Math.min(delay * 2, 8000)
    }
    void retry()
  }

  /** Called after duplicate suppression, then again after any asynchronous preflight. */
  function checkSource(params: Record<string, unknown>, epoch: ObjectiveEpoch): SourceCheck {
    const owner = account
    const binding = grantBinding
    const { endpoint, mode, source_rev } = params
    return () => {
      if (open(epoch) && typeof endpoint === "string") {
        try {
          const handle = handleIn(endpoint)
          const id = core.localTarget(`${machine}/${handle}`)
          const view = core.whoami(id)
          const cached = reported.get(id)
          if (mirrored(view) && reachable(view, now(), dayOnly)) {
            if (
              endpoint === `${owner}/${machine}/${handle}` &&
              cached &&
              cached.report.rev === source_rev &&
              typeof mode === "string" &&
              cached.report.modes.includes(mode)
            ) {
              const current = resolveSource(sourceInput(view, core.mirrorScope(id).incarnation))
              if (current?.key === cached.key) return current.local
            }
            send(epoch, view, now())
          } else resync()
        } catch {
          resync()
        }
      }
      sourceFailed(owner, binding, params)
      return null
    }
  }

  function holder(incarnation: string | null | undefined): string {
    const dot = incarnation?.indexOf(".") ?? -1
    if (!incarnation || dot <= 0) throw unavailable()
    return incarnation.slice(0, dot)
  }

  /** Send order determines the mapping, even if acknowledgements arrive out of order. */
  function outward({ epoch, pending }: Mirror, view: EndpointView, retiring = false): object {
    const { title, ...scope } = core.mirrorScope(view.id)
    const wake = view.wake ?? null
    if (retiring) epoch.senders.delete(view.id)
    else epoch.senders.set(view.id, { handle: handleIn(view.address), holder: view.kind === "human" ? null : holder(scope.incarnation), mirror: pending })
    return {
      ...scope,
      ...(chatSources && view.kind === "agent" ? { chat_source: chatReport(view, retiring ? null : scope.incarnation) } : {}),
      ...(title === undefined ? {} : { title: options.redact ? null : title }),
      address: view.address,
      kind: view.kind,
      harness: view.harness,
      model: view.model,
      cwd: options.redact ? null : view.cwd,
      labels: view.labels,
      status: view.status ? { state: view.status.state, note: options.redact ? "" : view.status.note } : null,
      presence: retiring && view.presence === "hibernated" ? "offline" : view.presence,
      last_seen: view.last_seen,
      ...(view.kind === "agent" ? { wake: retiring && !wake?.startsWith("hook:") ? null : wake, active_at: view.active_at ?? null } : {}),
    }
  }

  /**
   * the full mirror: the reachable rows and their parents, plus what the hub may still show reachable so it learns otherwise
   */
  function localViews(mirror: Mirror, renames?: OfflineRenames["handles"]): object[] {
    const views = core.mirrorCandidates(known, dayOnly).filter(mirrored)
    const at = now()
    const parentOf = parents(views)
    const kept = new Set<EndpointView>()
    const sent: EndpointView[] = []
    for (const view of views) {
      if (!reachable(view, at, dayOnly)) {
        if (known.has(handleIn(view.address))) sent.push(view)
        continue
      }
      for (let at: EndpointView | undefined = view; at && !kept.has(at); at = parentOf(at)) {
        kept.add(at)
        sent.push(at)
      }
    }
    known = new Set([...kept].map((view) => handleIn(view.address)))
    sourceInputs.clear()
    if (reported.size) {
      const ids = new Set([...kept].map((view) => view.id))
      for (const id of reported.keys()) if (!ids.has(id)) reported.delete(id)
    }
    mirror.epoch.senders.clear()
    return [...new Set(sent)].map((view) => {
      const row = outward(mirror, view, !kept.has(view) || !reachable(view, at, dayOnly))
      const was = renames?.[view.id]
      return was ? { ...row, was } : row
    })
  }

  /** a mirrored row's local parent, including one outside the mirror window */
  function parents(views: EndpointView[]): (view: EndpointView) => EndpointView | undefined {
    const byAddress = new Map(views.map((view) => [view.address, view]))
    return (view) => {
      if (!view.parent) return undefined
      const found = byAddress.get(view.parent)
      if (found) return found
      if (!view.parent.startsWith("local/")) return
      try {
        const parent = core.whoami(core.localTarget(`${machine}/${handleIn(view.parent)}`))
        if (!mirrored(parent)) return
        byAddress.set(parent.address, parent)
        return parent
      } catch {
        return
      }
    }
  }

  /** a delta's rows: `view` after the parents the hub may not have on this link, so it is placed under them */
  function withParents(view: EndpointView, at: number): EndpointView[] {
    if (!reachable(view, at, dayOnly) || !view.parent || known.has(handleIn(view.parent))) return [view]
    const parentOf = parents([])
    const chain = [view]
    for (let up = parentOf(view); up && !chain.includes(up) && !known.has(handleIn(up.address)); up = parentOf(up)) {
      known.add(handleIn(up.address))
      chain.unshift(up)
    }
    return chain
  }

  /** a delta goes out for a row a peer can reach or the hub may still show reachable; one it sent offline and historic is no longer known */
  function delta(view: EndpointView, at: number): boolean {
    if (!mirrored(view)) return false
    const handle = handleIn(view.address)
    if (reachable(view, at, dayOnly)) known.add(handle)
    else if (!known.delete(handle)) return false
    return true
  }

  /**
   * the full mirror in frames that fit the hub's, sent back to back. Several frames share a `sync`, and the hub marks offline
   * only what the whole sync left out, once its last frame is in; the first keeps `full`.
   */
  function fullMirror(
    mirror: Mirror,
    limit: number,
    renames?: OfflineRenames["handles"],
  ): { endpoints: object[]; full: boolean; sync?: { id: string; part: number; parts: number } }[] {
    const views = localViews(mirror, renames)
    // a hub keeps accepted parts even when it refuses a later one
    if (views.length > limit) throw new RelayError("too_large", `the mirror needs ${views.length} endpoints, over the hub's limit of ${limit}`)
    const frames = endpointParts(views)
    if (frames.length === 1) return [{ endpoints: frames[0]!, full: true }]
    const id = newId("sync")
    return frames.map((endpoints, i) => ({ endpoints, full: i === 0, sync: { id, part: i + 1, parts: frames.length } }))
  }

  function sendFull(mirror: Mirror, limit = Infinity, renames?: OfflineRenames["handles"]) {
    return Promise.all(fullMirror(mirror, limit, renames).map((params) => request("mirror", params, 0, mirror.epoch)))
  }

  /** the handle the hub knows a local endpoint by ("" for the human inbox), or null when it is not mirrored */
  function handleOf(endpoint: string): string | null {
    const view = core.whoami(endpoint)
    if (!mirrored(view)) return null
    return view.kind === "human" ? "" : handleIn(view.address)
  }

  /** a hub address (`<account>/<machine>/<handle>` or `<account>/<handle>`) as the local core writes it */
  function localAddress(address: unknown): unknown {
    if (typeof address !== "string" || !account || !address.startsWith(`${account}/`)) return address
    const rest = address.slice(account.length + 1)
    return core.remoteAddress(rest.includes("/") ? rest : `${account}/${rest}`)
  }

  /** the lowest seq a fresh subscribe must replay from: every delivery at or below it was acked */
  function cursor(): number {
    return inflight.size ? Math.min(...inflight) - 1 : ackedMax
  }

  function onFrame(epoch: ObjectiveEpoch, text: string) {
    let frame: Frame
    try {
      frame = JSON.parse(text) as Frame
    } catch {
      log("relay bridge: the hub sent a frame that is not JSON")
      return
    }
    if (frame.method) return onNotification(epoch, frame.method, frame.params as Record<string, unknown>)
    const waiter = frame.id !== undefined ? pending.get(frame.id) : undefined
    if (!waiter || waiter.socket !== epoch.socket) return
    pending.delete(frame.id!)
    if (!frame.error) return waiter.resolve(frame.result)
    const error = relayError(frame.error, "unavailable")
    const code = frame.error.data?.code
    if ((code === "rate_limited" || code === "unavailable") && error.retryAfterS !== undefined && error.retryAfterS > 0) {
      epoch.retryAt = Math.max(epoch.retryAt, now() + error.retryAfterS * 1000)
    }
    fromHub.set(error, definiteRefusal(frame.error) ? "refused" : "unknown")
    waiter.reject(error)
    // The handshake can retry an oversized mirror before it publishes a route.
    if (waiter.method === "mirror" && epoch.published) epoch.fail(error)
  }

  function onNotification(epoch: ObjectiveEpoch, method: string, params: Record<string, unknown>) {
    switch (method) {
      case "deliver": {
        const seq = params.seq
        if (!Number.isInteger(seq)) return
        inflight.add(seq as number)
        deliveries = deliveries.then(() => deliver(seq as number, params.endpoint, params.message as Envelope))
        return
      }
      case "endpoints": {
        if (typeof params.machine !== "string" || params.machine === machine) return
        if (typeof params.own === "boolean") core.setOther(params.machine, !params.own)
        try {
          if (params.released === true) {
            syncs.forget(params.machine)
            core.dropMachine(params.machine)
          } else applyEndpoints(params.machine, params.endpoints, params.full === true, params.sync)
        } catch (error) {
          log(`relay bridge: the endpoints of ${params.machine} were not applied: ${error instanceof Error ? error.message : String(error)}`)
        }
        linkPending(true)
        return
      }
      case "fleet":
        return remoteFleet(params)
      case "obj_chat_end":
        if (ready) hooks.objChatEnd?.(params)
        return
      case "obj_chat":
        if (ready) hooks.objChat?.(params, chatSources ? checkSource(params, epoch) : undefined)
        return
      case "revoked":
        revokedReason = typeof params.reason === "string" ? params.reason : null
        invalidateRoute(epoch)
        return
      case "rollout": {
        const notice = rolloutNotice(params)
        if (notice) {
          told = { socket: epoch.socket, notice }
          disconnect()
        }
        return
      }
    }
  }

  async function deliver(seq: number, target: unknown, message: Envelope) {
    try {
      let refused: string | null = null
      for (;;) {
        try {
          refused = inject(target, message)
          break
        } catch (error) {
          if (error instanceof RelayError) {
            refused = error.code
            break
          }
          const attempts = (injectFailures.get(seq) ?? 0) + 1
          injectFailures.set(seq, attempts)
          const why = error instanceof Error ? error.message : String(error)
          log(`relay bridge: delivery ${seq} failed (attempt ${attempts} of ${DEAD_LETTER_ATTEMPTS}): ${why}`)
          if (attempts >= DEAD_LETTER_ATTEMPTS) {
            await settled("reject", { seq, code: "dead_letter" })
            settle(seq)
            core.record("dead_letter", null, typeof message?.id === "string" ? message.id : null, { seq, target: String(target), attempts, error: why })
            return
          }
          await new Promise((resolve) => setTimeout(resolve, injectBackoffMs * 2 ** (attempts - 1)))
        }
      }
      if (refused !== null) {
        await settled("reject", { seq, code: refused })
        settle(seq)
        return
      }
      await settled("ack", { seqs: [seq] })
      settle(seq)
    } catch (error) {
      if (error instanceof RelayError && error.code === "unavailable") return
      log(`relay bridge: delivery ${seq} failed: ${error instanceof Error ? error.message : String(error)}`)
    }
  }

  /** admits a delivery to its local endpoint and tells the local waiters; the refusal's code, or null once admitted */
  function inject(target: unknown, message: Envelope): string | null {
    const endpoint = core.localTarget(target)
    if ((hooks.policyError() ?? core.inboundRefusal(endpoint, message)) !== null) return "policy_refused"
    if (core.admit(endpoint, message).duplicate) return null
    hooks.wake(endpoint)
    hooks.fleet({
      type: "message",
      machine: message.from.machine ?? null,
      id: message.id,
      thread: message.thread,
      kind: message.kind,
      from: localAddress(message.from.address),
      to: [core.addressOf(endpoint)],
      hop: message.hop,
    })
    return null
  }

  /** an ack or reject; one the hub's ack limit refuses waits its retry_after and goes again, while the link holds */
  async function settled(method: "ack" | "reject", params: object): Promise<void> {
    for (;;) {
      try {
        await request(method, params)
        return
      } catch (error) {
        if (!(error instanceof RelayError && error.code === "rate_limited")) throw error
        await new Promise((resolve) => setTimeout(resolve, (error.retryAfterS ?? 1) * 1000))
      }
    }
  }

  function settle(seq: number) {
    inflight.delete(seq)
    injectFailures.delete(seq)
    ackedMax = Math.max(ackedMax, seq)
  }

  function remoteFleet(event: Record<string, unknown>) {
    if (event.machine === machine) return
    if (
      event.type === "message" &&
      Array.isArray(event.to) &&
      account &&
      event.to.some((to) => typeof to === "string" && to.startsWith(`${account}/${machine}/`))
    )
      return
    const local: Record<string, unknown> = {
      ...event,
      ...(event.from !== undefined ? { from: localAddress(event.from) } : {}),
      ...(event.endpoint !== undefined ? { endpoint: localAddress(event.endpoint) } : {}),
    }
    if (Array.isArray(event.to)) local.to = event.to.map(localAddress)
    if (event.type === "activity" && typeof event.machine === "string" && typeof event.endpoint === "string") {
      try {
        const proxy = core.remoteEndpoint(event.machine, event.endpoint.slice(event.endpoint.lastIndexOf("/") + 1))
        const row = core.event(proxy, { kind: event.kind, tool: event.tool, summary: event.summary })
        local.id = row.id
      } catch {}
    }
    hooks.fleet(local)
  }

  /** resolves when the link is up, false when `ms` passed or the bridge stopped first */
  function linkUp(ms: number): Promise<boolean> {
    if (currentEpoch?.published && ws?.readyState === 1) return Promise.resolve(true)
    if (shutDown || parked) return Promise.resolve(false)
    return new Promise((resolve) => {
      const done = (up: boolean) => {
        clearTimeout(timer)
        waitingForLink = waitingForLink.filter((fn) => fn !== onUp)
        resolve(up)
      }
      const onUp = () => done(true)
      const timer = setTimeout(() => done(false), ms)
      waitingForLink.push(onUp)
    })
  }

  function unavailable(ErrorType = RelayError): RelayError {
    return new ErrorType("unavailable", `the hub is not connected${lastError ? ` (${lastError})` : ""}; try again`, 5)
  }

  /** a message to another account: one recipient, no fan-out, a short body, nothing private or attached; never stripped to fit */
  function crossAccount(params: SendParams, targets: unknown[]) {
    if (targets.length !== 1) throw new RelayError("invalid_params", "a message to another account goes to exactly one endpoint: no lists, groups or tree:")
    if (typeof params.body === "string") {
      const bytes = new TextEncoder().encode(params.body).length
      if (bytes > XLIMITS.bodyBytes)
        throw new RelayError("too_large", `a message to another account is at most ${XLIMITS.bodyBytes} bytes; this one is ${bytes}`)
    }
    if (params.attachments?.length) throw new RelayError("data_class_refused", "attachments stay in this account; send a reference instead")
    if (params.data_class === "private") throw new RelayError("data_class_refused", "a private message stays in this account")
  }

  /** what an earlier forward under the same client_id was answered */
  function answered(from: string, params: SendParams): SendResult | null {
    const earlier = core.forwarded(from, params)
    if (earlier) return earlier
    const kept = typeof params.client_id === "string" ? outbox?.find(from, params.client_id) : null
    return kept ? keptResult(kept) : null
  }

  async function forward(from: string, params: SendParams, origin: { tty?: boolean } = {}, beforeSend?: BeforeForward): Promise<SendResult> {
    const sender = core.addressOf(from)
    const targets = Array.isArray(params.to) ? params.to : [params.to]
    if (targets.some((to) => core.foreignAccount(to) !== null)) {
      // Until the first hello "another account" may be this one, and neither the judge nor the policy saw it as local.
      if (!account) {
        const earlier = answered(from, params)
        if (earlier) return earlier
        throw unavailable()
      }
      crossAccount(params, targets)
    }
    for (const to of targets) {
      SendTargetMiss.check(to, () => core.scopeCheck(from, to, typeof params.reply_to === "string" ? params.reply_to : undefined))
      const refusal = core.checkPolicy(sender, String(to))
      if (refusal) throw new RelayError("policy_refused", `${refusal} (${String(to)})`)
    }
    if (typeof params.body !== "string") throw new RelayError("invalid_params", "body must be a string")
    if (params.data_class === "private" && !options.privateOk) {
      throw new RelayError(
        "data_class_refused",
        "a private message stays on this machine; allow private messages in the bridge configuration to send them through the hub",
      )
    }
    const secret = findSecret(params.body) ?? (params.attachments ?? []).map((a) => findSecret(String(a?.path))).find(Boolean) ?? null
    if (secret) throw new RelayError("secret_refused", `the message looks like it carries a credential (${secret}); send a reference instead`)
    const earlier = answered(from, params)
    if (earlier) return earlier
    const handle = handleOf(from)
    if (handle === null)
      throw new RelayError("policy_refused", `${sender} is not mirrored to the hub (the bridge's mirror selectors), so it can't message other machines`)
    if (!currentEpoch?.published) {
      if (updating && outbox) {
        const restore = beforeSend?.()
        try {
          return keep(from, params, origin)
        } catch (error) {
          restore?.()
          throw error
        }
      }
      throw unavailable()
    }
    if (flushing) await flushing
    const clientId = params.client_id ?? newId("fwd")
    const sent = routed({ ...params, client_id: clientId })
    const deadline = Date.now() + forwardWaitMs
    let restore = beforeSend?.()
    let result: SendResult
    try {
      for (let tries = 0; ; ) {
        try {
          result = await request<SendResult>("forward", {
            from: handle,
            params: sent,
            hop_floor: core.causalHop(from),
            ...(origin.tty === undefined ? {} : { tty: origin.tty }),
          })
          break
        } catch (error) {
          if (error instanceof LostReply || (error instanceof RelayError && fromHub.get(error) === "unknown")) restore = undefined
          if (!(error instanceof RelayError && error.code === "unavailable")) throw error
          if (fromHub.has(error)) {
            const base = Math.min(maxMs, minMs * 2 ** tries++)
            const wait = Math.max(base / 2 + Math.random() * (base / 2), (error.retryAfterS ?? 0) * 1000)
            if (Date.now() + wait >= deadline) throw error
            await new Promise((resolve) => setTimeout(resolve, wait))
          } else if (Date.now() >= deadline || !(await linkUp(deadline - Date.now()))) throw unavailable()
        }
      }
    } catch (error) {
      restore?.()
      throw error
    }
    core.recordForward(from, { ...params, client_id: clientId }, result, origin)
    return result
  }

  /** what the hub is sent for a send: recipients routed to `<machine>/<handle>`, no wait or attachments */
  function routed(params: SendParams): SendParams {
    const targets = Array.isArray(params.to) ? params.to : [params.to]
    const sent: SendParams = { ...params, to: targets.map((to) => core.route(to)!) }
    delete (sent as { wait_s?: unknown }).wait_s
    delete sent.attachments
    // decisions stay on one broker, even in a forward queued before they existed
    delete sent.decision
    delete sent.choice
    return sent
  }

  /** a forward made while the hub is updating, kept in the outbox under its client_id and the thread it will be sent on */
  function keep(from: string, params: SendParams, origin: { tty?: boolean }): SendResult {
    const now = Date.now()
    const clientId = params.client_id ?? newId("fwd")
    const replied = typeof params.reply_to === "string" ? core.delivered(from, params.reply_to) : null
    const thread = typeof params.thread === "string" && params.thread ? params.thread : (replied?.thread ?? newId("thr"))
    const ttl = Number.isInteger(params.ttl_s) ? (params.ttl_s as number) : LIMITS.ttlDefaultS
    const item = outbox!.add({
      hub: options.url,
      account: account ?? "",
      machine,
      from,
      clientId,
      params: { ...params, client_id: clientId },
      tty: origin.tty ?? null,
      thread,
      hop: core.causalHop(from),
      createdAt: now,
      expiresAt: now + ttl * 1000,
    })
    return keptResult(item)
  }

  function keptResult(item: OutboxEntry): SendResult {
    return { id: item.clientId, thread: item.thread, hop: item.hop, deliveries: [], warnings: [OUTBOX_WARNING], queued: true }
  }

  /** a status message to the sender of a kept forward that will not be sent */
  function dropped(item: OutboxEntry, why: string) {
    const to = [item.params.to].flat().join(", ")
    try {
      core.judgeNotice(item.from, `relay: your message ${item.clientId} to ${to}, kept while the hub was updating, was not sent: ${why}`)
      hooks.wake(item.from)
    } catch (error) {
      log(`relay bridge: a kept message from ${item.from} was dropped (${why}): ${error instanceof Error ? error.message : String(error)}`)
    }
  }

  function expireOutbox() {
    for (const item of outbox?.expire(Date.now()) ?? []) dropped(item, "its ttl passed")
  }

  /** sends the outbox oldest first once linked; a dropped link leaves the rest for the next one */
  async function flush() {
    if (!outbox || flushing) return
    let done!: () => void
    flushing = new Promise((resolve) => {
      done = resolve
    })
    try {
      expireOutbox()
      for (let item = outbox.next(Date.now()); item && currentEpoch?.published; item = outbox.next(Date.now())) {
        let handle: string | null
        try {
          handle = handleOf(item.from)
        } catch {
          handle = null
        }
        if (handle === null) {
          outbox.remove(item.seq)
          dropped(item, "the sender is no longer mirrored to the hub")
          continue
        }
        if (item.hub !== options.url || item.machine !== machine || (item.account !== "" && item.account !== account)) {
          outbox.remove(item.seq)
          dropped(item, "the bridge now links to another hub, account or machine")
          continue
        }
        const origin = item.tty === null ? {} : { tty: item.tty }
        const left = outbox.pin(item, Date.now())
        try {
          const result = await request<SendResult>("forward", {
            from: handle,
            params: routed({ ...item.params, thread: item.thread, ttl_s: left }),
            hop_floor: item.hop,
            ...origin,
          })
          try {
            core.recordForward(item.from, item.params, result, origin)
          } catch (error) {
            log(`relay bridge: a sent message from the outbox was not recorded, kept to send again: ${error instanceof Error ? error.message : String(error)}`)
            await new Promise((resolve) => {
              flushTimer = setTimeout(resolve, minMs * 2)
            })
            continue
          }
          outbox.remove(item.seq)
          hooks.fleet({
            type: "message",
            id: result.id,
            thread: result.thread,
            kind: item.params.kind ?? "message",
            from: core.addressOf(item.from),
            to: result.deliveries.map((d) => d.address),
            hop: result.hop,
          })
        } catch (error) {
          if (error instanceof RelayError && (error.code === "unavailable" || error.code === "rate_limited")) {
            if (!fromHub.has(error)) {
              outbox.unsure(item.seq)
              break
            }
            outbox.unpin(item.seq)
            await new Promise((resolve) => {
              flushTimer = setTimeout(resolve, error.retryAfterS !== undefined ? error.retryAfterS * 1000 : minMs * 2)
            })
            continue
          }
          outbox.remove(item.seq)
          dropped(item, error instanceof RelayError ? `${error.code}: ${error.message}` : String(error))
        }
      }
    } finally {
      flushing = null
      done()
    }
  }

  function changed(endpoint: string) {
    const epoch = currentEpoch
    if (!ready || !epoch) return
    try {
      send(epoch, core.whoami(endpoint), now())
    } catch (error) {
      epoch.fail(error)
    }
  }

  /** a delta for `view` with the parents it needs, each sent offline when a peer can no longer reach it */
  function send(epoch: ObjectiveEpoch, view: EndpointView, at: number) {
    if (!delta(view, at)) {
      epoch.senders.delete(view.id)
      if (reported.has(view.id)) resync()
      return
    }
    sendDelta(epoch, (mirror) => withParents(view, at).map((row) => outward(mirror, row, !reachable(row, at, dayOnly))))
  }

  function sendDelta(epoch: ObjectiveEpoch, rows: (mirror: Mirror) => object[]) {
    void trackMirror(epoch, (mirror) => request("mirror", { endpoints: rows(mirror), full: false }, 0, epoch)).catch(epoch.fail)
  }

  let expiredAt = Number.NEGATIVE_INFINITY
  function expire() {
    const at = now()
    const epoch = currentEpoch
    if (!ready || !epoch || at - expiredAt < (options.expireEveryMs ?? EXPIRE_EVERY_MS)) return
    expiredAt = at
    try {
      const missing = new Set(reported.keys())
      for (const view of core.mirrorCandidates(known, dayOnly).filter(mirrored)) {
        missing.delete(view.id)
        if (reachable(view, at, dayOnly) !== known.has(handleIn(view.address))) send(epoch, view, at)
        else sourceChanged(view, true)
      }
      if (missing.size) resync()
    } catch (error) {
      epoch.fail(error)
    }
  }

  type GrantJob = ReturnType<FederatedCore["objGrantDue"]>[number]

  async function drainGrants() {
    if (shutDown || grantRunning || !grantLink.connected()) return
    grantRunning = true
    try {
      while (grantLink.connected()) {
        const jobs = core.objGrantDue()
        if (!jobs.length) break
        const epoch = currentEpoch
        if (!epoch) break
        const results = await Promise.allSettled(jobs.map((job) => dispatchGrant(job, epoch)))
        for (const result of results) if (result.status === "rejected") throw result.reason
      }
    } finally {
      grantRunning = false
    }
  }

  /** A general mirror delta may omit rows. A grant needs every selected ancestor and both parties acknowledged. */
  async function dispatchGrant(job: GrantJob, epoch: ObjectiveEpoch) {
    const linked = () => open(epoch) && grantLink.connected()
    const active = () => linked() && core.objGrantActive(job)
    let confirming = false
    try {
      if (!active()) return core.objGrantDrop(job)
      const placement = () =>
        JSON.stringify(
          core.objGrantMirrors(job).map((id) => {
            const scope = core.mirrorScope(id)
            return [id, handleOf(id), scope.incarnation, scope.parent_ep, scope.parent_addr]
          }),
        )
      const sent = await trackMirror(epoch, async (mirror) => {
        const views = core.objGrantMirrors(job).map((id) => core.whoami(id))
        if (!views.every(mirrored)) return null
        const original = placement()
        for (let i = 0; i < views.length; i += MIRROR_NOW_BATCH) {
          if (i && (!active() || placement() !== original)) return false
          const endpoints = views.slice(i, i + MIRROR_NOW_BATCH).map((view) => outward(mirror, view, !reachable(view, now(), dayOnly)))
          await request("mirror", { endpoints, full: false }, 0, epoch)
        }
        return original
      })
      if (!active()) return
      if (sent === null) return core.objGrantDrop(job)
      if (sent !== placement()) throw unavailable()
      const child = handleOf(job.worker)!
      const spend = job.spend
      if (spend) {
        const from = handleOf(spend.granter)!
        const { granter: _, ...params } = spend
        const answer = await request<{ endpoint?: string; mapping: NonNullable<EndpointView["objective"]> | null }>("bridge_grant_map", {
          binding: epoch.binding,
          op_id: job.op_id,
          ...params,
          from,
          child,
          child_holder: job.holder,
        })
        if (!active()) return
        if (answer?.mapping === null) return core.objGrantDrop(job)
        const mapping = answer?.mapping
        if (
          !mapping ||
          typeof answer.endpoint !== "string" ||
          !answer.endpoint ||
          typeof mapping.item !== "string" ||
          typeof mapping.short_id !== "string" ||
          typeof mapping.address !== "string" ||
          !mapping.address.startsWith(`${account}/`)
        )
          throw unavailable()
        core.objGrantAnswered(job, { endpoint: answer.endpoint, mapping: { item: mapping.item, short_id: mapping.short_id, address: mapping.address } })
        return
      }
      const { mapping, endpoint } = job.answer!
      confirming = true
      const item = await request<{ id: string; agent: string | null; state_category: string; archived_at: string | null }>("obj_forward", {
        from: child,
        method: "obj_get",
        params: { item: mapping.address },
      })
      if (!active()) return
      if (handleOf(job.worker) !== child) throw unavailable()
      if (
        item?.id !== mapping.item ||
        item.agent !== endpoint ||
        item.archived_at !== null ||
        !["triage", "backlog", "unstarted", "started"].includes(item.state_category)
      )
        return core.objGrantDrop(job)
      core.objGrantConfirmed(job)
    } catch (error) {
      if (!linked()) return
      if (!core.objGrantActive(job)) return core.objGrantDrop(job)
      if (error instanceof RelayError) {
        if (job.spend && !["unavailable", "rate_limited", "method_not_found"].includes(error.code)) return core.objGrantDrop(job)
        if (confirming && error.code === "not_found" && !error.message.startsWith("no endpoint ")) return core.objGrantDrop(job)
      }
      core.objGrantRetry(job, grantRetry, error instanceof RelayError ? error.retryAfterS : undefined)
    }
  }

  async function mirrorNow(endpoints: string[]): Promise<boolean> {
    const epoch = currentEpoch
    if (!ready || !epoch) return false
    return trackMirror(epoch, async (mirror) => {
      let sent = false
      for (let i = 0; i < endpoints.length; i += MIRROR_NOW_BATCH) {
        if (!open(epoch)) throw unavailable()
        const at = now()
        const rows: object[] = []
        for (const id of endpoints.slice(i, i + MIRROR_NOW_BATCH)) {
          let view: EndpointView
          try {
            view = core.whoami(id)
          } catch {
            epoch.senders.delete(id)
            continue
          }
          if (delta(view, at)) rows.push(outward(mirror, view, !reachable(view, at, dayOnly)))
          else epoch.senders.delete(id)
        }
        if (!rows.length) continue
        await Promise.all(endpointParts(rows).map((part) => request("mirror", { endpoints: part, full: false }, 0, epoch)))
        sent = true
      }
      return sent
    }).catch(() => false)
  }

  function renamed(endpoint: string, was: string) {
    const epoch = currentEpoch
    if (!ready || !epoch) {
      if (known.has(was) && account && grantLink.target) {
        offlineRenames ??= { account, target: grantLink.target, handles: {} }
        offlineRenames.handles[endpoint] ??= was
        core.objState(renameKey, JSON.stringify(offlineRenames))
      }
      return
    }
    try {
      const view = core.whoami(endpoint)
      if (!mirrored(view)) return resync()
      known.delete(was)
      known.add(handleIn(view.address))
      sendDelta(epoch, (mirror) => [{ ...outward(mirror, view, !reachable(view, now(), dayOnly)), was }])
    } catch (error) {
      epoch.fail(error)
    }
  }

  function resync() {
    const epoch = currentEpoch
    if (ready && epoch) void trackMirror(epoch, (mirror) => sendFull(mirror)).catch(epoch.fail)
  }

  function activity(endpoint: string, row: ActivityRow) {
    if (!ready) return
    const handle = handleOf(endpoint)
    if (handle === null) return
    fireAndForget("event", { from: handle, kind: row.kind, tool: row.tool ?? undefined, summary: options.redact ? undefined : (row.summary ?? undefined) })
  }

  function local(event: LocalDelivery) {
    if (!mirrorLocal || !ready || localQueue.length >= LOCAL_BUFFER) return
    let from: string | null
    let to: string[]
    try {
      from = handleOf(event.from)
      to = event.to.flatMap((endpoint) => {
        const handle = handleOf(endpoint)
        return handle === null ? [] : [handle]
      })
    } catch {
      return
    }
    if (from === null || !to.length) return
    localQueue.push({ from, to: to.slice(0, LOCAL_EVENTS.recipients), kind: event.kind, at: event.at, id: idHash(event.id), thread: idHash(event.thread) })
    localTimer ??= setTimeout(flushLocal, localFlushMs)
  }

  function flushLocal() {
    localTimer = undefined
    const batch = localQueue
    localQueue = []
    if (!ready) return
    for (let i = 0; i < batch.length; i += LOCAL_EVENTS.perFrame) fireAndForget("local_events", { events: batch.slice(i, i + LOCAL_EVENTS.perFrame) })
  }

  async function contacts(): Promise<XListed[]> {
    if (!connected) throw unavailable()
    return (await request<{ contacts: XListed[] }>("list", { contacts: true })).contacts
  }

  async function machineWake(params: { url: string | null; secret?: string }): Promise<{ set: boolean }> {
    if (!connected) throw unavailable()
    return request<{ set: boolean }>("machine_wake", params)
  }

  function status(): BridgeStatus {
    const state: BridgeState = connected ? "linked" : updating ? "updating" : parked ? "parked" : "connecting"
    const rollout = updating ? { id: updating.notice.id, since: updating.since } : null
    return { enabled: true, machine, account: account || null, url: options.url, connected, state, rollout, last_error: lastError, since }
  }

  function relink() {
    if (shutDown) return
    parked = false
    yielding = false
    attempt = 0
    clearTimeout(retryTimer)
    leaveUpdating()
    if (ws) {
      if (!currentEpoch?.published) relinked = true
      return
    }
    void reconnect().then(() => {
      if (!token && !ws) setState(false, "no hub credential; log in again")
    })
  }

  async function stop() {
    shutDown = true
    disconnect()
    clearInterval(grantTimer)
    clearTimeout(retryTimer)
    clearTimeout(localTimer)
    clearTimeout(flushTimer)
    leaveUpdating()
    localQueue = []
    for (const fn of waitingForLink.splice(0)) fn()
    const socket = ws
    ws = null
    for (const retry of [...sourceRetries]) retry()
    if (socket && socket.readyState <= 1) socket.close(1000, "the broker stopped")
  }

  connect()
  /** a method on a global topic: checked here as a forward is, then the hub runs it as `from` */
  async function topicForward(
    from: string,
    method: string,
    params: Record<string, unknown>,
    origin: { tty?: boolean; narrow?: boolean } = {},
  ): Promise<unknown> {
    const handle = handleOf(from)
    if (handle === null)
      throw new RelayError(
        "policy_refused",
        `${core.addressOf(from)} is not mirrored to the hub (the bridge's mirror selectors), so it can't reach global topics`,
      )
    const sent = { ...params }
    if (method === "publish") {
      if (sent.data_class === "private" && !options.privateOk)
        throw new RelayError(
          "data_class_refused",
          "a private message stays on this machine; allow private messages in the bridge configuration to publish them",
        )
      if (sent.attachments !== undefined) throw new RelayError("invalid_params", "a global topic takes no attachments")
      const secret = typeof sent.body === "string" ? findSecret(sent.body) : null
      if (secret) throw new RelayError("secret_refused", `the message looks like it carries a credential (${secret}); send a reference instead`)
    }
    if (!currentEpoch?.published) throw unavailable()
    if (flushing) await flushing
    return request("topic_forward", {
      from: handle,
      method,
      params: sent,
      ...(method === "publish" ? { hop_floor: core.causalHop(from) } : {}),
      ...(origin.tty === undefined ? {} : { tty: origin.tty }),
      ...(origin.narrow ? { narrow: true } : {}),
    })
  }

  function objectiveSender(id: string): Sender {
    if (!core.objEndpointLive(id) || core.machineOf(id) !== null) throw unavailable()
    const handle = handleOf(id)
    if (handle === null)
      throw new RelayError(
        "policy_refused",
        `${core.addressOf(id)} is not mirrored to the hub (the bridge's mirror selectors), so it can't reach the org's objectives`,
      )
    if (handle === "") {
      if (id !== core.humanId()) throw unavailable()
      return { handle, holder: null }
    }
    return { handle, holder: holder(core.mirrorScope(id).incarnation) }
  }

  async function objForward(from: string, method: string, params: Record<string, unknown>, origin: ObjectiveOrigin = {}): Promise<unknown> {
    const epoch = currentEpoch
    const route = liveRoute()
    if (!epoch || !route) throw unavailable()
    requireOrgPart(route, method, params)
    const sender = objectiveSender(from)
    let snapshot = epoch.mirrors.size ? Promise.all(epoch.mirrors) : undefined
    let deadline: number | undefined
    for (;;) {
      if (flushing) await waitOnEpoch(epoch, flushing)
      else {
        const latest = epoch.senders.get(from)?.mirror
        const pending = snapshot ?? (latest && epoch.mirrors.has(latest) ? latest : undefined)
        if (!pending) break
        deadline ??= Date.now() + replyTimeoutMs
        await waitOnEpoch(epoch, pending, deadline)
        snapshot = undefined
      }
      if (liveRoute() !== route) throw unavailable()
    }
    requireOrgPart(route, method, params)
    origin.verify?.()
    if (origin.launcher) {
      if (origin.launcher.link !== chatLink) throw unavailable()
      origin.launcher.verify?.()
    }
    const { handle, holder } = objectiveSender(from)
    const sent = epoch.senders.get(from)
    if (liveRoute() !== route || sender.holder !== holder || sent?.handle !== handle || sent.holder !== holder || epoch.mirrors.has(sent.mirror))
      throw unavailable()
    const waitS = Math.min(Math.max(Number(params.wait_s ?? 0) || 0, 0), LIMITS.waitMaxS)
    return request(
      "obj_forward",
      {
        from: handle,
        method,
        params,
        ...(origin.tty === undefined ? {} : { tty: origin.tty }),
        ...(origin.narrow ? { narrow: true } : {}),
      },
      waitS * 1000,
      epoch,
    )
  }

  return {
    forward,
    changed,
    sourceChanged,
    mirrorNow,
    expire,
    resync,
    renamed,
    activity,
    local,
    contacts,
    machineWake,
    status,
    relink,
    stop,
    topics: () => hubTopics,
    topicForward,
    objectives: () => liveRoute()?.has("objectives") ?? false,
    objectiveRoute: liveRoute,
    objForward,
    chatSync: () => (ws?.readyState === 1 ? chatLink : null),
  }
}

/** the handle an address ends in ("" for a human's `<...>/`) */
function handleIn(address: string): string {
  return address.slice(address.lastIndexOf("/") + 1)
}
