import {
  AGENT_SEARCH,
  type AgentCandidate,
  agentNotFoundMessage,
  SendTargetMiss,
  LOCAL_ADDRESSES,
  legacyAddresses,
  OBJ_MUTATING,
  objEventHides,
  peekAnchor,
  type ObjectivesProvider,
  type ObjHost,
  type ObjProviderFrame,
  type ObjTag,
  RATE_LIMITS,
  parseLimits,
  wireLimits,
  type RateLimits,
} from "@scp-dev/core"
import { AsyncLocalStorage } from "node:async_hooks"
import { type ChildProcess, execFile, spawn as spawnChild } from "node:child_process"
import { createHash, randomBytes, randomUUID } from "node:crypto"
import { type BigIntStats, chmodSync, linkSync, lstatSync, readdirSync, readFileSync, realpathSync, rmdirSync, unlinkSync } from "node:fs"
import { createServer, type Server } from "node:net"
import { homedir } from "node:os"
import { dirname, isAbsolute, join, posix, sep, win32 } from "node:path"
import { setTimeout as sleep } from "node:timers/promises"
import {
  type Attachment,
  BROKER_CAPABILITIES,
  BROKER_STOPPING,
  BROKER_WAKES,
  type Claim,
  CLI_NAME,
  type EndpointView,
  isTopicAddress,
  LIMITS,
  type MailWait,
  matches,
  parseTopic,
  type Published,
  type PublishResult,
  type TopicView,
  parsePolicy,
  type Policy,
  PREAMBLE,
  type Presence,
  PROTOCOL,
  parseFrame,
  RelayError,
  type ScopeActor,
  type ScopePreset,
  type SendParams,
  type SendResult,
  SERVER_FIELDS,
  SPAWN_PROVIDER,
  type Sql,
  type StopWaitResult,
  stripControl,
  type Surface,
  type ProcessObservation,
  type SessionPresence,
  type SessionProbe,
  type Wake,
} from "@scp-dev/core"
import { FederatedCore, type JudgeLimits, type JudgeOrigin } from "@scp-dev/hub"
import type { RelayClient } from "./client"
import { type Bridge, type BridgeConfig, type BridgeHooks, type LauncherOrigin, remoteSend, startBridge } from "./bridge"
import { type ChatClock, ChatLaunches, missingChat, monotonic, ownsChat, type Reservation, unconfirmed } from "./chat-launches"
import { type Deliver, type JudgeClientFactory, JudgeGate } from "./judge-gate"
import { ownsBrokerLock, releaseBrokerLock, sameFile, takeBrokerLock } from "./lock"
import { encodeLine, LineReader, LineWriter, MAX_LINE } from "./ndjson"
import { objectiveErrorDetail, requireOrgPart, reviewMethod, servesReviews } from "./obj-route"
import { accountHome, accountHomeVerified, policyPath as defaultPolicyPath, privateDir, shortHostname, socketPath } from "./paths"
import { ProcessReader } from "./process-key"
import { runnerService } from "./runners"
import { writeSessionMarker } from "./sessions"
import { Conn } from "./socket"
import { HookCalls, type HookHandler, type HookParams, validateHook } from "./hook"
import { Outbox } from "./outbox"
import { type Database, openDatabase } from "./sqlite"
import { type BrokerTask, startTasks, type Tasks } from "./tasks"
import { startWakers, type Wakers } from "./wakers"

// Allow the launcher its 5 s harness group grace plus 5 s to finish cleanup.
const LAUNCHER_KILL_GRACE_MS = 10_000

export interface BrokerOptions {
  hook?: HookHandler

  dir: string
  /** the policy file; missing means open */
  policyPath?: string | undefined
  /** the user part of addresses */
  user?: string | undefined
  /** exit after this long with no connection and nothing waiting (default 30 min); 0 never */
  idleMs?: number | undefined
  now?: (() => number) | undefined
  /** extra roots attachments may point into, besides the sender's cwd */
  roots?: string[] | undefined
  /** bytes queued for one connection before fleet events to it are dropped and replies end it (default 4 MiB) */
  outboundCapBytes?: number | undefined
  /** requests one connection may have in flight (default 32) */
  maxPending?: number | undefined
  /** how long a request line may stay unfinished (default 30 s) */
  partialLineMs?: number | undefined
  /** where the broker reports its own failures (default stderr) */
  log?: ((line: string) => void) | undefined
  /** this host's machine name on the hub (default the bridge's), and for `machine:` selectors (default the short hostname) */
  machine?: string | undefined
  /** the link to the hub; without it the broker never opens a network connection */
  bridge?: BridgeConfig | undefined
  /** reads the bridge configuration again for bridge_relink; one that appeared or names another hub or machine restarts the broker */
  bridgeConfig?: (() => Promise<BridgeConfig | undefined>) | undefined
  /** experimental: another link to other machines in place of the hub's, started only when `bridge` is unset */
  link?: LinkFactory | undefined
  /** how often presence that decays without a request (a hook-only endpoint) is checked for changes (default 60 s) */
  presenceEveryMs?: number | undefined
  /** how often the broker checks it still owns its socket and lock, stopping once another broker or a wiped state directory took them (default 2 s) */
  ownershipEveryMs?: number | undefined
  /** when a process started, as a harness-instance key spells it (default `ps`); a spawn's worker stops counting once its process's differs */
  startOf?: ((pid: number, expected: string) => string | undefined) | undefined
  /** broker environment for limits, judge keys and SCP_OBJ_CHAT_REMOTE_PEEK (default the process environment) */
  env?: Record<string, string | undefined> | undefined
  /** the judge model client for a policy's `judge.model` (default the provider's HTTP API) */
  judgeClient?: JudgeClientFactory | undefined
  /** overrides of the judge caps */
  judgeLimits?: Partial<JudgeLimits> | undefined
  /** runner configuration, default runners.json beside the policy file */
  runnersPath?: string | undefined
  /** the wake hooks' configuration file (default wakers.json beside the policy file), read again when it changes */
  wakersPath?: string | undefined
  /** the wake hooks by provider, in place of the file */
  wakers?: Record<string, unknown> | undefined
  /** wake hooks this broker has built in, by provider (the reference CLI's `spawn`), configured even without a wakers file; a configured provider of the same name replaces one */
  builtinWakers?: Record<string, unknown> | undefined
  /** an external objectives provider (SPEC appendix I) in place of the broker's own storage for its local spaces */
  objectivesProvider?: ObjectivesProvider | undefined
  /** how often the host calls an external provider missed are retried (default 30 s) */
  objectivesRetryMs?: number | undefined
  /** the side chat launcher (`swarm obj-chat`) the broker starts for objectives side chats; without it a chat start fails `unsupported` */
  objChatCommand?: string[] | undefined
  /** Monotonic time and timers for hub chat confirmation. */
  chatClock?: ChatClock | undefined
  /** in-process tasks run on an interval with the broker's view of its local agents */
  tasks?: BrokerTask[] | undefined
  /** seconds without activity before an agent is historic (default `$SCP_HISTORIC_AFTER_S`, else `LIMITS.historicAfterS`); `Infinity` never */
  historicAfterS?: number | undefined
}

/** what a link gets from the broker: its core, the remote hooks a bridge gets, and a send as a local endpoint or a mirrored one through the judge */
export interface LinkContext {
  core: FederatedCore
  hooks: BridgeHooks
  send: (from: string, params: SendParams, origin: Pick<JudgeOrigin, "tty" | "unverified" | "machine">) => Promise<SendResult>
}

export type LinkFactory = (context: LinkContext) => Bridge

export interface Broker {
  socket: string
  core: FederatedCore
  bridge: Bridge | null
  judge: JudgeGate
  policyFile: string
  stopped: Promise<void>
  stop(): Promise<void>
}

interface Connection {
  closeWaiters?: Set<() => void>
  /** the hello did not announce `local_addresses`: a client before SPEC 1.1, which reads local addresses as `me/` */
  legacy?: boolean
  agentSearch?: boolean
  hookCalls?: HookCalls
  plainObserver?: boolean

  reader: LineReader
  writer: LineWriter
  endpoint?: string | undefined
  /** a connection that only looks: list, status, watch, log and policy */
  observer: boolean
  /** set when the connection claimed the human inbox: whether it said a terminal was attached */
  tty?: boolean
  /** the connection holds the human inbox */
  human?: boolean
  /** a human hello bound to the agent of this shell's lineage said a terminal was attached: the human at that agent's shell */
  terminal?: boolean
  /**
   * the lineage endpoint of an observer, or of a hello bound to it: the connection sees and acts with that endpoint's view,
   * never widening unless `own`, and never counts as connected
   */
  lineage?: string | undefined
  /** the lineage endpoint is the one of the harness whose shell runs the command, bound with no grant: it acts with the endpoint's session reach */
  own?: boolean
  /** the connection claimed with a grant or a wake ticket, as a spawn holding its worker does: it may give a durable ref */
  holder?: boolean
  /** a broker wake's waker run bound by its wake ticket: the connection acts only while the ticket is current */
  ticket?: string
  /** a hook's connection: it posts activity and status, and never counts as connected */
  transient?: boolean
  /** The admitted binding and the original hook claim, kept separately across repairs. */
  process?: string
  caller?: string
  callerSession?: string
  processKey?: string
  binding?: Promise<void>
  hookDeadline?: number
  harnessSession?: string
  sessionHook?: boolean
  reportEpoch?: number | null
  /** a one-shot CLI command's connection: its comings and goings are not fleet presence events */
  brief?: boolean
  /** the endpoint whose wake this connection set: it counts as its waker until it closes or sets none */
  waker?: string | undefined
  cwd?: string | undefined
  watching: boolean
  /** the objectives spaces this connection watches (`obj_watch`): `all` it can see, or space ids */
  objWatch?: "all" | Set<string> | undefined
  closed: boolean
  inFlight: number
  /** lines read but not started while `inFlight` is at the cap; the socket is paused meanwhile */
  queue: string[]
  queueHead: number
  lineTimer?: ReturnType<typeof setTimeout> | undefined
  eofTimer?: ReturnType<typeof setTimeout>
  /** once input ends, answer the complete lines before closing the writer */
  inputEnd?: "too_large" | "eof"
  /** the connection holds its endpoint as a harness session's tool surface, which a newer one of that session supersedes */
  surface?: Surface & { instance: string }
}

/** the caller the broker is when it calls its objectives provider itself (Appendix I, host calls) */
const OBJ_SYSTEM = { principal: "system", kind: "human" as const, name: "relay", steward: true, read_only: false }
const OBJ_SHORT_ID = /^[A-Z][A-Z0-9]{0,9}-\d{1,9}$/
const SWEEP_MS = 10 * 60_000
const POLICY_RETRY_MS = 3_000
/** this broker process, so a host copy of a send left pending by an earlier process is not taken for one still running */
const BOOT = randomUUID()
const PRESENCE_MS = 60_000
/** how long a broker wake's run holds what it was offered: past the time its harness takes to queue it */
const TICKET_HOLD_S = 180
const OWNERSHIP_MS = 2_000
/** time for accepted requests to settle before the output drain */
const PENDING_GRACE_MS = 2_000
const ASK_REGISTRATION_WAIT_MS = 250
/** superseded tool surfaces the broker keeps refusing, newest kept */
const SUPERSEDED_KEPT = 1024
const INSTANCE = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/
/** pending connects the socket queues before refusing more: hooks of many sessions arrive in bursts */
const LISTEN_BACKLOG = 1024
/** how long a hibernate waits for the hub to take its mirror */
const HIBERNATE_BARRIER_MS = 10_000
const OBSERVER_METHODS = new Set(["list", "snapshot", "watch", "log", "policy", "policy_check", "cloud_status", "bridge_relink", "topics"])
const SCOPE_METHODS = new Set([
  "rules",
  "rules_set",
  "rules_widen",
  "rules_lift",
  "grant",
  "group",
  "admin",
  "peers",
  "why",
  "spawn_exit",
  "spawn_steers",
  "spawn_end",
  "spawn_via",
  "peek",
  "peek_set",
  "peek_who",
  "topic_create",
  "topic_add",
  "topic_open",
  "topic_rm",
])
/** a publish's wire result: no per-subscriber deliveries; a held one reaches nobody yet */
function publishWire(result: SendResult | Published, topic: string): PublishResult {
  const { deliveries: _, ...rest } = result as Published
  if (result.held)
    return { id: result.id, thread: result.thread, hop: result.hop, topic: topic.trim(), seq: 0, reached: 0, queued: 0, refused: 0, held: result.held }
  return rest as PublishResult
}

function wireSubscribed(result: { topic: string; cursor: number; replayed: number }): { topic: string; cursor: number; replayed: number } {
  return { topic: result.topic, cursor: result.cursor, replayed: result.replayed }
}

const CHANGES_SCOPE = new Set(["rules_set", "rules_widen", "rules_lift", "group"])
/** how often a waiting ask rechecks whether its recipients ended, since only deliveries to the asker wake it */
const ASK_RECHECK_MS = 1000
/** how often a waiting stop rechecks its workers, since a worker's exit or lapse wakes no one */
const STOP_RECHECK_MS = 1000
const TRANSIENT_METHODS = new Set([
  "event",
  "status",
  "whoami",
  "inject",
  "injected",
  "peek_turn",
  "stop_wait",
  "prompted",
  "title_infer",
  "subagent_title",
  "wake",
])
const GRANT_UNBOUND = `a spawn-env grant binds only a new harness process: run the harness with it, or name the child (${CLI_NAME} spawn-env --name / --as)`

/** the workers' messages and handbacks a stop's push would show, and those of theirs left unread past it */
function workerResults(result: StopWaitResult): number {
  return result.messages.length - (result.others_shown ?? 0) + result.more
}

/** the workers still running that sent none of the messages a stop's push would show, and those not joined yet */
function othersRunning(result: StopWaitResult): number {
  const senders = new Set(result.messages.slice(0, result.messages.length - (result.others_shown ?? 0)).map((m) => m.from.address))
  return result.workers.filter((address) => !senders.has(address)).length + result.starting
}

type Request = { jsonrpc?: string; id?: string | number | null; method?: unknown; params?: unknown }

/** whether a process runs (one of another user's counts too) */
function running(pid: number): boolean {
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as { code?: string }).code === "EPERM"
  }
}

const STARTS_TTL_MS = 5000
const STARTS_TIMEOUT_MS = 10_000
const STARTS_MAX_BUFFER = 16 * 1024 * 1024
/** every process's start time by pid, from one `ps` read that began at `at` */
let starts: { at: number; byPid: Map<number, string> } | undefined
let reading: Promise<void> | undefined
/** when each harness-instance key (`<pid>:<start>`) first missed or mismatched the table: its answer waits for a table read after that */
const doubted = new Map<string, number>()

/** the `ps -A -o pid=,lstart=` output (C locale) as start times by pid, runs of whitespace as `-` */
export function parseStarts(text: string): Map<number, string> {
  const byPid = new Map<number, string>()
  for (const line of text.split("\n")) {
    const match = /^\s*(\d+)\s+(\S.*?)\s*$/.exec(line)
    if (!match) continue
    const start = match[2]!.replace(/\s+/g, "-")
    if (/^[A-Za-z0-9:-]{1,64}$/.test(start)) byPid.set(Number(match[1]), start)
  }
  return byPid
}

/** reads the process table again in the background, one read at a time */
function readStarts(): Promise<void> {
  reading ??= new Promise<void>((resolve) => {
    const at = Date.now()
    try {
      execFile(
        "ps",
        ["-A", "-o", "pid=,lstart="],
        { timeout: STARTS_TIMEOUT_MS, maxBuffer: STARTS_MAX_BUFFER, env: { PATH: process.env.PATH ?? "/usr/bin:/bin", LC_ALL: "C" } },
        (error, stdout) => {
          if (!error) starts = { at, byPid: parseStarts(stdout) }
          reading = undefined
          resolve()
        },
      )
    } catch {
      reading = undefined
      resolve()
    }
  })
  return reading
}

/**
 * when `pid` started, as a harness-instance key spells it (`ps -o lstart=` in the C locale, runs of whitespace as `-`), from a process table
 * read in the background at most every few seconds, so the broker's loop never waits on ps. A pid the table misses or has with another start
 * is unknown until a table read that began after it was seen, so a pid reused since never fails against the old start
 */
function startedAt(pid: number, expected: string): string | undefined {
  const now = Date.now()
  const table = starts
  if (!table || table.at <= now - STARTS_TTL_MS) void readStarts()
  if (!table) return undefined
  const start = table.byPid.get(pid)
  const key = `${pid}:${expected}`
  if (start === expected) {
    doubted.delete(key)
    return start
  }
  const since = doubted.get(key)
  if (since !== undefined && table.at > since) return start
  if (since === undefined) {
    if (doubted.size > 1024) doubted.clear()
    doubted.set(key, now)
  }
  void readStarts()
  return undefined
}

/** who a connection acts for, for the calls only the harness process holding an endpoint may make through its hooks */
/** a view whose waker the broker runs on its periodic check: hibernated, or with a broker wake */
function wakeable(view: EndpointView): boolean {
  return view.presence === "hibernated" || BROKER_WAKES.includes(view.wake as Wake)
}

function hookOf(s: Conn<Connection>) {
  return {
    transient: s.data.transient === true,
    ...(s.data.process ? { process: s.data.process } : {}),
    ...(s.data.harnessSession ? { harnessSession: s.data.harnessSession } : {}),
    ...(s.data.reportEpoch !== undefined ? { reportEpoch: s.data.reportEpoch } : {}),
    onTakeover(epoch: number) {
      s.data.reportEpoch = epoch
    },
  }
}

export async function startBroker(options: BrokerOptions): Promise<Broker> {
  const dir = privateDir(options.dir)
  const lock = takeBrokerLock(join(dir, "broker.lock"))
  const socket = socketPath(dir)
  const hooks = { late: 0, abandoned: 0 }
  const connections = new Set<Conn<Connection>>()
  const waiters = new Map<string, Map<() => void, MailWait>>()
  const policyFile = options.policyPath ?? defaultPolicyPath()
  if (!options.policyPath && !accountHomeVerified())
    (options.log ?? console.error)(`relay broker: the user database has no home for this account; the policy path ${policyFile} comes from HOME`)
  let policyText: string | null | undefined
  let policyError: string | null = null
  let policyRetry: { text: string | null; at: number; logged: Set<string> } | undefined
  const outboundCap = options.outboundCapBytes ?? 4 * 1024 * 1024
  const maxPending = options.maxPending ?? 32
  const partialLineMs = options.partialLineMs ?? 30_000
  const log = options.log ?? ((line: string) => console.error(line))
  const idleMs = options.idleMs ?? 30 * 60_000
  let idleTimer: ReturnType<typeof setTimeout> | undefined
  let objRetry: ReturnType<typeof setTimeout> | undefined
  let pending = 0
  let closing = false
  let stopping: Promise<void> | undefined
  let resolveStopped!: () => void
  const stopped = new Promise<void>((resolve) => (resolveStopped = resolve))
  const previousUmask = process.umask(0o077)
  let db!: Database
  let core!: FederatedCore
  let judge!: JudgeGate
  const objProvider = options.objectivesProvider
  /** Keyed asks and turns in progress, by caller and client_id. */
  const objSending = new Set<string>()
  /** Calls that can block session repair before a host job exists. */
  const objAttempts = new Set<{ method: string; payload: Record<string, unknown> }>()
  const registrationWaiters = new Map<string, { promise: Promise<void>; done: () => void }>()
  /** whether the broker serves objectives now: its own engine, or an external provider that answered its capabilities */
  let objServed = !objProvider?.start
  const providerTarget = objProvider
    ? createHash("sha256")
        .update(objProvider.destination ?? objProvider.name)
        .digest("hex")
    : ""
  const providerBinding = () => {
    if (!objServed) return { target: providerTarget, home: null }
    const home = objProvider?.providerOps?.()?.home
    return home ? { target: providerTarget, home } : undefined
  }
  let providerJobsRunning = false
  /** a pass was asked for while one ran: the running pass reads the due jobs again before it ends */
  let providerJobsAgain = false
  let bridge: Bridge | null = null
  let wakers: Wakers | null = null
  let listener!: Server
  const hookProcesses = new AsyncLocalStorage<Map<number, string | null>>()
  const reader = new ProcessReader(process.platform, undefined, undefined, Date.now, (pid) => starts?.byPid.get(pid))
  const observations = new AsyncLocalStorage<{ rows: Map<number, ProcessObservation>; confirmed?: number }>()
  /** the side chat launchers this broker started, by chat */
  const objChats = new Map<string | Reservation, ChildProcess>()
  const chatClock = options.chatClock ?? monotonic
  let launches!: ChatLaunches
  const awaitingStart = new Map<Reservation, () => void>()
  const onExpiry = new Map<Reservation, () => void>()
  let bound: BigIntStats | undefined
  let direct = false
  const remotePeek = (options.env ?? process.env).SCP_OBJ_CHAT_REMOTE_PEEK === "1"
  const chatCommand = testChatCommand(options.env ?? process.env) ?? options.objChatCommand
  try {
    const socketDir = privateDir(dirname(socket))
    for (const entry of readdirSync(socketDir, { withFileTypes: true })) {
      if (!entry.isSocket() || !/^\.scp-[A-Za-z0-9_-]{5}$/.test(entry.name)) continue
      try {
        unlinkSync(join(socketDir, entry.name))
      } catch {}
    }
    db = openDatabase(join(dir, "relay.db"))
    db.exec("PRAGMA journal_mode = WAL")
    db.exec("PRAGMA synchronous = NORMAL")
    db.exec("PRAGMA busy_timeout = 5000")
    db.exec("PRAGMA cache_size = -65536")
    db.exec("PRAGMA mmap_size = 268435456")
    chmodSync(join(dir, "relay.db"), 0o600)
    const sql: Sql = db
    const machine = options.machine ?? options.bridge?.machine
    core = new FederatedCore(sql, {
      retireProxies: true,
      mailWaits: (id) => waiters.get(id)?.values(),
      ...compact({ user: options.user, machine, now: options.now }),
      hostname: shortHostname(),
      hash: (value) => createHash("sha256").update(value).digest("hex"),
      transaction: (fn) => db.transaction(fn),
      limits: brokerLimits(options.env ?? process.env),
      ...compact({ hostWriteFails: testHook(options.env ?? process.env, "SCP_TEST_HOST_WRITE_FAILS") }),
      ...compact({ historicAfterS: options.historicAfterS ?? historicAfter((options.env ?? process.env).SCP_HISTORIC_AFTER_S) }),
      alive: running,
      processPlatform: process.platform,
      observeProcess: (pid, purpose) => {
        const prepared = observations.getStore()
        if (purpose === "confirm" && prepared?.confirmed !== pid) return
        return prepared?.rows.get(pid) ?? (purpose === "liveness" ? reader.liveness(pid) : undefined)
      },
      startOf: (pid, expected) => {
        const supplied = hookProcesses.getStore()
        return supplied ? (supplied.get(pid) ?? undefined) : (options.startOf ?? startedAt)(pid, expected)
      },
    })
    if (testHook(options.env ?? process.env, "SCP_TEST_ASK_REGISTER_FAULT") === "crash") {
      const add = core.objJobAdd.bind(core)
      core.objJobAdd = (kind, payload, delay) => {
        if (kind === "obj_ask_sent" && typeof (payload as { message?: unknown })?.message === "string") process.exit(86)
        return add(kind, payload, delay)
      }
    }
    core.migrate()
    launches = new ChatLaunches(
      db,
      {
        link: () => bridge?.chatSync?.() ?? null,
        route: (chat) => core.objState(`hubchat:${chat}`, "1"),
        cleanup: stopReserved,
        admit(row, state) {
          const start = awaitingStart.get(row)
          if (!start) return
          awaitingStart.delete(row)
          if (state === "starting") start()
          else launches.stop(row)
        },
        warn: () => log("relay broker: retrying a chat registry write"),
      },
      options.now,
      chatClock,
      testChatGrace(options.env ?? process.env),
    )
    core.objRefHome = objRefHome
    core.relabelMachine()
    core.resetConnections()
    if (options.objectivesProvider)
      core.objExternal = {
        binding: providerBinding,
        mapGrant: (d) => core.objJobAdd("obj_grant_map", { ...d, client_id: `grant:${d.endpoint}` }, 0),
        release: (agent, parent) => core.objJobAdd("obj_release", { agent, to: parent ?? "none" }, 0),
        answered: (message, from, body) => core.objJobAdd("obj_answered", { message, from, body }, 0),
      }
    core.sweep()
    objFlush()
    core.hibernateHeld()
    JudgeGate.recover(sql)
    judge = new JudgeGate({
      sql,
      core,
      now: options.now ?? Date.now,
      env: options.env ?? process.env,
      client: options.judgeClient,
      limits: {
        endpointPerMinute: core.rates.pairPerMinute,
        endpointPerHour: core.rates.pairPerHour,
        treePerMinute: core.rates.treePerMinute,
        treePerHour: core.rates.treePerHour,
        ...options.judgeLimits,
      },
      log,
      wake,
      afterRelease: (notify, hold) => {
        try {
          notify()
        } catch (error) {
          try {
            log(`relay_after_commit_error holdRelease ${hold} (${error instanceof Error ? error.name : "error"})`)
          } catch {}
        }
      },
      holdAsk: (id, tag, insert) =>
        db.transaction(() => {
          insert()
          core.objState(`hold:${id}`, JSON.stringify(tag))
        }),
      accountUnknown: () => bridge?.status().account === null,
      expired: (id) => {
        objHoldRefused(id).catch((error) => log(`relay broker: an expired hold's chat turn was not taken back: ${(error as Error).message}`))
      },
    })
    judge.sweep()
    // Both runtimes can unlink the bind name on close. Give each listener its own name, no longer than relay.sock.
    const bind = join(socketDir, `.scp-${randomBytes(4).toString("base64url").slice(0, 5)}`)
    const stale = lstatSync(socket, { bigint: true, throwIfNoEntry: false })
    await listen(bind)
    if (stale && sameFile(socket, stale)) unlinkSync(socket)
    try {
      linkSync(bind, socket)
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      if (code !== "EPERM" && code !== "ENOTSUP" && code !== "EXDEV") throw error
      if (!ownsBrokerLock(lock)) throw error
      listener.close()
      direct = true
      bound = undefined
      await listen(socket)
    }
    try {
      unlinkSync(bind)
    } catch {}
  } catch (error) {
    if (objRetry) clearTimeout(objRetry)
    closeListener()
    launches?.close()
    db?.close()
    releaseBrokerLock(lock)
    throw error
  } finally {
    process.umask(previousUmask)
  }

  async function listen(path: string) {
    listener = createServer({ allowHalfOpen: true }, (raw) => {
      const s = new Conn<Connection>(
        raw,
        {
          reader: new LineReader(MAX_LINE),
          writer: new LineWriter(),
          observer: false,
          watching: false,
          closed: false,
          inFlight: 0,
          queue: [],
          queueHead: 0,
        },
        { data: onData, drain: flush, pending: (s) => s.data.writer.pending, eof: onEof, finishing: wakeConnection, close: (s) => onClose(s) },
      )
      if (closing) {
        s.end()
        return
      }
      connections.add(s)
      activity()
    })
    await new Promise<void>((resolve, reject) => {
      listener.once("error", reject)
      // the kernel caps the backlog (macOS: kern.ipc.somaxconn, 128 by default)
      listener.listen({ path, backlog: LISTEN_BACKLOG }, () => {
        listener.off("error", reject)
        resolve()
      })
    })
    listener.on("error", (error) => log(`relay broker: the socket listener failed: ${error.message}`))
    if (!ownsBrokerLock(lock)) throw new Error("the relay broker lost its lock before it could listen")
    bound = lstatSync(path, { bigint: true })
    chmodSync(path, 0o600)
  }

  function closeListener() {
    if (direct && (!bound || !sameFile(socket, bound))) listener.unref()
    else listener?.close()
  }

  const sweeper = setInterval(() => {
    core.sweep()
    objFlush()
    void providerJobs()
    judge.sweep()
    try {
      db.exec("PRAGMA wal_checkpoint(PASSIVE)")
    } catch {}
  }, SWEEP_MS)
  const known = new Map<string, Presence>()
  const superseded = new Set<string>()
  const wakes = new Map<string, string | null | undefined>()
  for (const view of localViews()) {
    known.set(view.id, view.presence)
    wakes.set(view.id, view.wake)
  }
  const presenceTimer = setInterval(() => {
    core.endExited()
    const live = new Set<string>()
    for (const view of localViews()) {
      live.add(view.id)
      if ((known.get(view.id) ?? "offline") !== view.presence) presenceChanged(view)
      else if (wakes.has(view.id) && wakes.get(view.id) !== view.wake) bridge?.changed(view.id)
      wakes.set(view.id, view.wake)
      if (wakeable(view)) wakers?.kick(view.id)
    }
    for (const id of known.keys()) if (!live.has(id)) known.delete(id)
    for (const id of wakes.keys()) if (!live.has(id)) wakes.delete(id)
    bridge?.expire?.()
  }, options.presenceEveryMs ?? PRESENCE_MS)
  const ownership = setInterval(() => {
    if (closing || ownsState()) return
    log(`relay broker: ${socket} or its lock was removed or taken over; stopping`)
    void stop()
  }, options.ownershipEveryMs ?? OWNERSHIP_MS)
  ownership.unref?.()

  /** whether the socket path and the lock are still this broker's */
  function ownsState(): boolean {
    try {
      return !!bound && sameFile(socket, bound) && ownsBrokerLock(lock)
    } catch {
      return false
    }
  }
  const remoteHooks: BridgeHooks = {
    wake,
    fleet: notifyFleet,
    policyError: () => {
      loadPolicy()
      return policyError
    },
    log,
    reconcileChats: (link) => launches.connected(link),
    objChatEnd: (params) => {
      if (closing || typeof params.chat !== "string") return
      const status = bridge?.status()
      const row = launches.find(params.chat)
      if (row) {
        if (status?.account) {
          const owned = launches.find(params.chat, { hub: status.url, account: status.account, machine: status.machine })
          if (owned && owned.endpoint === params.endpoint) launches.stop(owned)
        }
        return
      }
      if (core.objState(`hubchat:${params.chat}`) === "1") core.objState(`hubchat:${params.chat}`, "")
      objChatStop(params.chat, typeof params.endpoint === "string" ? params.endpoint : undefined)
    },
    objChat: hubChat,
  }
  if (options.bridge || options.link) loadPolicy()
  if (options.bridge)
    bridge = startBridge({
      ...options.bridge,
      core,
      chatCommand,
      onRemote: remoteHooks,
      outbox: new Outbox(db),
      now: options.now,
      grantRetryMs: options.objectivesRetryMs,
    })
  else if (options.link)
    bridge = options.link({
      core,
      hooks: remoteHooks,
      send: (from, params, { tty, unverified, machine }) => judge.send(from, params, compact({ tty, unverified, machine }), deliver),
    })
  const objStart = async () => {
    if (objServed || !objProvider?.start) return
    await objProvider.start().then(
      () => {
        objServed = true
      },
      (error) => log(`relay broker: the objectives provider is not ready: ${error instanceof Error ? error.message : String(error)}`),
    )
  }
  await objStart()
  let principalStamp = ""
  let principalSync: Promise<boolean> = Promise.resolve(true)
  /** sends the principals, one sync after another, so an older snapshot never lands after a newer one */
  const syncPrincipals = (force = true): Promise<boolean> => {
    principalSync = principalSync.then(async () => {
      if (!objProvider?.syncPrincipals || closing) return true
      const stamp = core.objPrincipalStamp()
      if (!force && stamp === principalStamp) return true
      return objProvider.syncPrincipals(core.objPrincipalRecords()).then(
        () => {
          principalStamp = stamp
          return true
        },
        () => false,
      )
    })
    return principalSync
  }
  /** brings the provider's principal records up to date when this host's changed (Appendix I, principals); a provider that missed a change is unavailable */
  const principalsFresh = async () => {
    if (!objProvider?.syncPrincipals || core.objPrincipalStamp() === principalStamp) return
    if (!(await syncPrincipals(false))) throw new RelayError("unavailable", "the objectives provider did not take this machine's principals")
  }
  void syncPrincipals()
  const principalTimer = objProvider?.syncPrincipals ? setInterval(() => void syncPrincipals(), 60_000) : undefined
  principalTimer?.unref?.()
  const providerRetry = objProvider
    ? setInterval(() => {
        void objStart()
        void providerJobs()
      }, options.objectivesRetryMs ?? 30_000)
    : undefined
  providerRetry?.unref?.()
  const stopProviderFrames = objProvider?.subscribe?.(
    (frame) => {
      if (!closing) onProviderFrame(frame)
    },
    {
      get: () => (closing ? null : core.objState("provider_cursor")),
      set: (cursor) => {
        if (!closing) core.objState("provider_cursor", cursor)
      },
    },
  )
  if (objProvider) {
    core.objExternal = {
      binding: providerBinding,
      busy: (tool, hook) => {
        const either = (id: unknown) => id === tool || id === hook
        for (const key of objSending) if (key.startsWith(`${tool}\0`) || key.startsWith(`${hook}\0`)) return true
        for (const { method, payload } of objAttempts) {
          if (method === "obj_grant_map" && (either(payload.endpoint) || either(payload.granter))) return true
          if (method === "obj_idem_store" && either(payload.caller)) return true
          if (method === "obj_ask_sent" && payload.to === tool) return true
        }
        return false
      },
      drain: () => {
        if (!closing) void providerJobs()
      },
      mapGrant: (d) => {
        void providerJob("obj_grant_map", { ...d, client_id: `grant:${d.endpoint}` })
      },
      release: (agent, parent) => {
        core.objJobAdd("obj_release", { agent, to: parent ?? "none" }, 0)
        void Promise.resolve().then(() => providerJobs())
      },
      answered: (message, from, body) => {
        core.objJobAdd("obj_answered", { message, from, body }, 0)
        void (asksRegistering.get(message) ?? Promise.resolve()).then(() => providerJobs())
      },
    }
    void providerJobs()
  } else {
    core.objAskPending = (tool, hook) => {
      for (const { method, payload } of objAttempts) {
        if (method === "obj_ask" && (payload.to === tool || payload.to === hook)) return true
      }
      return false
    }
  }
  wakers = startWakers({
    core,
    path: options.wakersPath ?? join(dirname(policyFile), "wakers.json"),
    wakers: options.wakers,
    builtin: options.builtinWakers,
    dir,
    machine: options.machine ?? options.bridge?.machine ?? shortHostname(),
    now: options.now ?? Date.now,
    log,
    changed: (endpoint) => presenceChanged(core.whoami(endpoint)),
  })
  for (const view of localViews()) if (wakeable(view)) wakers.kick(view.id)
  const configured = { known: (provider: string) => wakers?.known(provider) ?? false }
  const tasks: Tasks = startTasks(options.tasks ?? [], {
    agents: () => core.localAgents(),
    hibernate(endpoint, provider, ref) {
      if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
      presenceChanged(core.brokerHibernate(endpoint, { wake: provider, ref }, configured))
      wakers?.kick(endpoint)
    },
    unhibernate(endpoint) {
      if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
      presenceChanged(core.brokerHibernate(endpoint, { wake: "none" }))
    },
    kick: (endpoint) => wakers?.kick(endpoint),
    log,
  })

  /** links the bridge again with the credential on disk; a configuration this broker cannot take without a restart stops it */
  async function relink(): Promise<object> {
    const config = options.bridgeConfig ? await options.bridgeConfig() : options.bridge
    if (!config || (bridge && config.url === options.bridge?.url && config.machine === options.bridge?.machine)) {
      bridge?.relink()
      return bridge?.status() ?? { enabled: false }
    }
    setImmediate(() => void stop())
    return { enabled: false, restarting: true }
  }

  function activity() {
    if (idleTimer) clearTimeout(idleTimer)
    idleTimer = undefined
    if (!closing && idleMs > 0 && connections.size === 0 && pending === 0) idleTimer = setTimeout(() => void stop(), idleMs)
  }

  function loadPolicy() {
    let text: string | null
    try {
      text = readFileSync(policyFile, "utf8")
    } catch (error) {
      const code = (error as NodeJS.ErrnoException).code
      const dangling = code === "ENOENT" && lstatSync(policyFile, { throwIfNoEntry: false }) !== undefined
      if (code !== "ENOENT" || dangling) {
        policyText = undefined
        policyRetry = undefined
        policyError = dangling
          ? `the relay policy at ${policyFile} is a link to a missing file; messages are refused until it is fixed`
          : `the relay policy at ${policyFile} cannot be read (${code ?? String(error)}); messages are refused until it is fixed`
        return
      }
      text = null
    }
    if (text === policyText && !policyError) return
    if (policyRetry?.text !== text) policyRetry = undefined
    if (policyRetry && (options.now ?? Date.now)() < policyRetry.at) return
    let policy: Policy | null
    try {
      policy = text === null ? null : parsePolicy(JSON.parse(text))
    } catch (error) {
      policyError = `the relay policy at ${policyFile} is invalid (${error instanceof Error ? error.message : String(error)}); messages are refused until it is fixed`
      return
    }
    try {
      core.setPolicy(policy)
      judge.configure(policy?.judge)
      policyText = text
      policyError = null
      bridge?.resync()
      policyRetry = undefined
    } catch (error) {
      const message = thrownText(error)
      policyError = `the relay policy at ${policyFile} could not be applied (${message}); messages are refused until it loads`
      const logged = policyRetry?.logged ?? new Set<string>()
      policyRetry = { text, at: (options.now ?? Date.now)() + POLICY_RETRY_MS, logged }
      if (!logged.has(message)) {
        logged.add(message)
        log(`relay broker: ${policyError}`)
      }
    }
  }

  function policyInfo(): { file: string; state: "open" | "loaded" | "error"; error?: string } {
    loadPolicy()
    if (policyError) return { file: policyFile, state: "error", error: policyError }
    return { file: policyFile, state: policyText === null ? "open" : "loaded" }
  }

  function brokerInfo() {
    return { socket, dir, pid: process.pid, policy: policyInfo() }
  }

  /** a response; a connection whose unread bytes, this response included, would pass the cap is ended (one response alone always goes) */
  function write(s: Conn<Connection>, value: unknown) {
    if (s.data.closed || s.isFinishing) return
    const line = encodeLine(s.data.legacy ? legacyAddresses(value) : value)
    const queued = unread(s)
    if (queued > 0 && queued + line.length > outboundCap) {
      log(`relay broker: ended a connection with ${queued} bytes it did not read and a ${line.length} byte response`)
      onClose(s)
      s.socket.destroy()
      return
    }
    s.data.writer.pushBytes(line)
    flush(s)
  }

  /** bytes queued for a connection that its peer has not taken yet */
  function unread(s: Conn<Connection>): number {
    return s.data.writer.pending + s.unsent
  }

  function flush(s: Conn<Connection>) {
    if (!s.data.closed) s.data.writer.flush((bytes) => s.write(bytes))
  }

  const runners = runnerService(core, options.runnersPath ?? process.env.SCP_RUNNERS_FILE ?? join(dirname(policyFile), "runners.json"))

  /** a fleet event to every watcher; a watcher that falls more than the cap behind gets one lagged notice and is unsubscribed */
  /** this host's own endpoints, mirrored rows of other machines left out */
  function localViews(): EndpointView[] {
    return core.list({ all: true }).filter((view) => core.machineOf(view.id) === null)
  }

  /** counts `s` as the waker of `endpoint`, or of none, and reports the presence that moves */
  /** the endpoint's waiting calls return and look again, as when it turned wakeable */
  function release(endpoint: string) {
    const waiting = waiters.get(endpoint)
    waiters.delete(endpoint)
    for (const fn of waiting?.keys() ?? []) fn()
  }

  function setWaker(s: Conn<Connection>, endpoint: string | undefined) {
    const was = s.data.waker
    if (was === endpoint) return
    s.data.waker = endpoint
    if (was) {
      const wake = core.whoami(was).wake
      core.waker(was, false, { grace: s.data.transient === true })
      if (!presenceMoved(was) && core.whoami(was).wake !== wake) bridge?.changed(was)
    }
    if (endpoint) {
      core.waker(endpoint, true)
      presenceMoved(endpoint)
      release(endpoint)
    }
    for (const root of [was, endpoint]) if (root) subagentsMoved(root)
  }

  /** a root's in-process subagents show its wake and the presence it gives them: those that moved are reported */
  function subagentsMoved(root: string) {
    for (const id of core.subagentsOf(root)) {
      const wake = core.whoami(id).wake
      if (!presenceMoved(id) && wakes.get(id) !== wake) bridge?.changed(id)
      wakes.set(id, wake)
    }
  }

  /** reports an endpoint's presence when it is not the one last reported; whether it was not */
  function presenceMoved(id: string): boolean {
    const view = core.whoami(id)
    if ((known.get(id) ?? "offline") === view.presence) return false
    presenceChanged(view)
    return true
  }

  /** an endpoint's presence changed outside a connection's own hello or close: watchers and the other machines hear it */
  function presenceChanged(view: EndpointView) {
    known.set(view.id, view.presence)
    notifyFleet({
      type: "presence",
      endpoint: view.address,
      presence: view.presence,
      harness: view.harness,
      labels: view.labels,
      ...(view.wake_failed ? { wake_failed: view.wake_failed } : {}),
      ...(view.wake_declined ? { wake_declined: view.wake_declined } : {}),
    })
    bridge?.changed(view.id)
  }

  /** after a join, rename or leave: the session's marker, the fleet and the hub's mirror learn it; `was` is the handle before */
  function membership(view: EndpointView, session: string | null, joined: boolean, was?: string) {
    const handle = view.address.slice(view.address.lastIndexOf("/") + 1)
    if (session && !session.startsWith("sub:")) {
      try {
        writeSessionMarker(dir, session, { joined, handle })
      } catch (error) {
        log(`relay broker: the session marker was not written: ${error instanceof Error ? error.message : String(error)}`)
      }
    }
    known.set(view.id, view.presence)
    notifyFleet({ type: "presence", endpoint: view.address, presence: view.presence, harness: view.harness, labels: view.labels })
    if (was !== undefined && was !== handle) bridge?.renamed(view.id, was)
    else bridge?.changed(view.id)
  }

  function sessionPresence(): Map<string, SessionPresence> {
    const live = new Map<string, SessionPresence>()
    const of = (id: string) => {
      let entry = live.get(id)
      if (!entry) {
        entry = { connections: 0, wakers: 0, sessions: [] }
        live.set(id, entry)
      }
      return entry
    }
    for (const s of connections) {
      const { data } = s
      const endpoint = !data.transient && !data.lineage && !data.observer && data.endpoint
      if (inputEnded(s)) {
        if (endpoint) of(endpoint).draining = true
        if (data.waker) of(data.waker).draining = true
        continue
      }
      if (endpoint) {
        const presence = of(endpoint)
        presence.connections++
        if (data.waker === endpoint) presence.countedWaker = true
        if (data.processKey) {
          presence.processKeys ??= []
          presence.processKeys.push(data.processKey)
        }
        if (data.harnessSession) presence.sessions.push(data.harnessSession)
      }
      if (data.waker) of(data.waker).wakers++
    }
    return live
  }

  function sessionOperation<T extends { endpoint: EndpointView }>(run: (probe: SessionProbe) => T) {
    const offline: Conn<Connection>[] = []
    let binding!: SessionProbe
    const result = core.sessionOperation(
      sessionPresence,
      (probe) => {
        binding = probe
        return run(probe)
      },
      (visibleTo) => {
        for (const s of connections) {
          if (!s.data.watching || s.data.closed) continue
          const viewer = viewerOf(s)
          if (viewer === undefined || visibleTo(viewer)) offline.push(s)
        }
      },
    )
    const align = (id: string, from: string, to: string) => {
      for (const { data } of connections) {
        if (data.endpoint !== id) continue
        if (data.process === from) data.process = to
        if (data.surface?.process === from) data.surface.process = to
      }
    }
    if (binding.aligned) align(binding.aligned.id, binding.aligned.from, binding.aligned.to)
    if (result.merge) {
      const { retired, retiredEpoch, from, survivor, session } = result.merge
      const survivorEpoch = core.reportEpoch(survivor)
      const prior = binding.attempt?.before.find((row) => row.id === retired)?.process
      const accepted = core.processOf(survivor)
      if (prior && accepted && prior !== accepted) align(retired, prior, accepted)
      for (const { data } of connections) {
        if (data.endpoint === retired) {
          data.endpoint = survivor
          data.reportEpoch = data.reportEpoch === retiredEpoch ? survivorEpoch : null
        }
        if (data.lineage === retired) data.lineage = survivor
        if (data.waker === retired) data.waker = survivor
      }
      known.delete(retired)
      wakes.delete(retired)
      wakes.set(survivor, result.endpoint.wake)
      release(retired)
      release(survivor)
      notifyFleet({ type: "presence", endpoint: from, presence: "offline" }, offline)
      membership(result.endpoint, session, true, result.merge.survivorWas)
      subagentsMoved(survivor)
      bridge?.resync()
    } else if (binding.releasedHook) bridge?.sourceChanged?.(core.whoami(binding.releasedHook))
    return { ...result, admitted: result.merge ? core.processOf(result.merge.survivor) : binding.admitted?.process }
  }

  /** the tool surfaces other connections than `s` hold `endpoint` with */
  function surfacesOf(s: Conn<Connection>, endpoint: string): Surface[] {
    const found: Surface[] = []
    for (const c of connections) if (c !== s && !c.data.closed && c.data.endpoint === endpoint && c.data.surface) found.push(c.data.surface)
    return found
  }

  /** the endpoints other connections than `s` hold as tool surfaces of harness instance `process` and harness session `session` */
  function holdersOf(s: Conn<Connection>, process: string, session: string): string[] {
    const found: string[] = []
    for (const c of connections) {
      const surface = c.data.surface
      if (c !== s && !c.data.closed && c.data.endpoint && surface?.process === process && surface.harness_session === session) found.push(c.data.endpoint)
    }
    return found
  }

  /** a newer tool surface took `view` over: the older surfaces of its harness instance are told so, closed, and refused from now on */
  function supersede(s: Conn<Connection>, view: EndpointView, process: string | undefined) {
    for (const c of connections) {
      const surface = c.data.surface
      if (c === s || c.data.endpoint !== view.id || !surface || surface.process !== (process ?? null)) continue
      superseded.delete(surface.instance)
      superseded.add(surface.instance)
      if (superseded.size > SUPERSEDED_KEPT) superseded.delete(superseded.values().next().value!)
      write(c, { jsonrpc: "2.0", method: "superseded", params: { endpoint: view.address } })
      c.end()
    }
  }

  /** a background session took over its origin's endpoint: the session marker follows the handle and the origin's old connections close */
  function handOver(s: Conn<Connection>, view: EndpointView, handedOff: { from: string; retired: string }) {
    membership(view, core.sessionOf(view.id), true, handedOff.from)
    for (const c of connections) if (c.data.endpoint === handedOff.retired && c !== s) c.end()
  }

  function notifyFleet(event: Record<string, unknown>, prefiltered?: Conn<Connection>[]) {
    const at = new Date((options.now ?? Date.now)()).toISOString()
    let line: Uint8Array | undefined
    const views = new Map<string, Set<string>>()
    const frames = []
    for (const s of prefiltered ?? connections) {
      if (!s.data.watching || s.data.closed) continue
      const viewer = prefiltered ? undefined : viewerOf(s)
      let bytes: Uint8Array
      if (viewer === undefined) {
        const frame = { jsonrpc: "2.0", method: "fleet", params: { at, ...event } }
        if (s.data.legacy) bytes = encodeLine(legacyAddresses(frame))
        else {
          line ??= encodeLine(frame)
          bytes = line
        }
      } else {
        let seen = views.get(viewer)
        if (!seen) {
          seen = core.visibleTo(viewer)
          views.set(viewer, seen)
        }
        const shown = filterEvent(event, seen, viewer)
        if (!shown) continue
        const frame = { jsonrpc: "2.0", method: "fleet", params: { at, ...shown } }
        bytes = encodeLine(s.data.legacy ? legacyAddresses(frame) : frame)
      }
      frames.push({ s, bytes })
    }
    for (const { s, bytes } of frames) {
      const queued = unread(s)
      if (queued + bytes.length > outboundCap) {
        s.data.watching = false
        s.data.writer.push({ jsonrpc: "2.0", method: "fleet", params: { at, type: "lagged", queued_bytes: queued } })
      } else {
        s.data.writer.pushBytes(bytes)
      }
      flush(s)
    }
  }

  /** a fleet event cut to what a scoped viewer may see, or null when it may see none of it */
  function filterEvent(event: Record<string, unknown>, seen: Set<string>, viewer: string): Record<string, unknown> | null {
    if (event.type === "message") {
      const to = (event.to as string[]).filter((address) => seen.has(address))
      if (!seen.has(String(event.from)) || !to.length) return null
      if (typeof event.via === "string" && !core.topicVisible(viewer, event.via)) {
        const { via: _, ...rest } = event
        return { ...rest, to }
      }
      return { ...event, to }
    }
    return typeof event.endpoint !== "string" || seen.has(event.endpoint) ? event : null
  }

  /** whether the connection is the human at a terminal, the only one exempt from scopes and shown everything */
  function atTerminal(s: Conn<Connection>): boolean {
    return s.data.human === true && s.data.tty === true
  }

  /**
   * the endpoint whose view a connection gets; undefined for the human at a terminal, which sees everything. The human without a terminal, and an
   * observer with no lineage endpoint, see what the human may message with no exemption
   */
  function viewerOf(s: Conn<Connection>): string | undefined {
    if (s.data.lineage) return s.data.lineage
    if (s.data.observer || s.data.human) return atTerminal(s) ? undefined : core.humanId()
    return s.data.endpoint
  }

  function actorOf(s: Conn<Connection>): ScopeActor {
    if (s.data.lineage) return { kind: "endpoint", id: s.data.lineage, auth: s.data.own ? "self" : "lineage" }
    if (s.data.observer || s.data.human) return { kind: "human", tty: atTerminal(s) }
    return { kind: "endpoint", id: s.data.endpoint!, auth: "session" }
  }

  /** binds a hello to the agent endpoint its lineage lands on, acting with lineage auth, or with `own` as that endpoint (self auth) */
  function bindLineage(s: Conn<Connection>, endpoint: string, params: Record<string, unknown>, own = false) {
    s.data.endpoint = endpoint
    s.data.lineage = endpoint
    s.data.own = own
    s.data.brief = true
    s.data.cwd = typeof params.cwd === "string" ? params.cwd : undefined
    return {
      endpoint: core.whoami(endpoint),
      capabilities: helloCapabilities(),
      server_time: new Date().toISOString(),
      limits: wireLimits({ ...LIMITS, ...core.rates, ...(options.objectivesProvider?.limits() ?? core.objectives.limits) }),
      preamble: PREAMBLE,
      broker: brokerInfo(),
    }
  }

  /** whether the hub took these endpoints' mirror within HIBERNATE_BARRIER_MS, so the machine may be suspended at once */
  async function mirrorBarrier(endpoints: string[]): Promise<boolean> {
    if (!bridge?.mirrorNow || !endpoints.length) return false
    let timer: ReturnType<typeof setTimeout> | undefined
    const timeout = new Promise<boolean>((resolve) => {
      timer = setTimeout(() => resolve(false), HIBERNATE_BARRIER_MS)
    })
    try {
      return await Promise.race([bridge.mirrorNow(endpoints), timeout])
    } finally {
      clearTimeout(timer)
    }
  }

  /** a delivery reached `endpoint`: its waiters return, and a hibernated one's wake hook runs when due */
  function wake(endpoint: string) {
    for (const id of [endpoint, core.wakesRoot(endpoint)]) {
      const set = id ? waiters.get(id) : undefined
      if (!set) continue
      waiters.delete(id!)
      for (const fn of set.keys()) fn()
    }
    wakers?.kick(endpoint)
  }

  function inputEnded(s: Conn<Connection>): boolean {
    return s.isFinishing || s.data.closed || s.data.inputEnd !== undefined
  }

  function wakeConnection(s: Conn<Connection>) {
    for (const done of s.data.closeWaiters ?? []) done()
  }

  /** A deadline cut short by EOF, close or a delivery to the optional endpoint. */
  function waiter(s: Conn<Connection>, ms: number, mail?: MailWait) {
    const endpoint = mail && s.data.endpoint
    const { promise, resolve } = Promise.withResolvers<void>()
    const done = () => {
      clearTimeout(timer)
      if (endpoint) waiters.get(endpoint)?.delete(done)
      s.data.closeWaiters?.delete(done)
      resolve()
    }
    const timer = setTimeout(done, ms)
    if (endpoint && mail) {
      let set = waiters.get(endpoint)
      if (!set) {
        set = new Map()
        waiters.set(endpoint, set)
      }
      set.set(done, mail)
    }
    s.data.closeWaiters ??= new Set()
    s.data.closeWaiters.add(done)
    if (inputEnded(s)) done()
    return { promise, done }
  }

  /**
   * a stop's push with worker results to show while other workers still run: waits on, peeking, for more of theirs to show with them until
   * none came for ${LIMITS.pushQuietS} s, ${LIMITS.pushGraceS} s after it began (which may run past the stop's wait), the push budget is
   * full (`more`), no other worker runs ({@link othersRunning}), a prompt came or the connection closed
   */
  async function gather(
    result: StopWaitResult,
    peek: ReturnType<typeof hookOf> & { prompts?: number; peek: boolean },
    s: Conn<Connection>,
  ): Promise<StopWaitResult> {
    const gathering = (r: StopWaitResult) => workerResults(r) > 0 && !r.more && !r.prompted && !r.wakeable && othersRunning(r) > 0
    const cap = Date.now() + LIMITS.pushGraceS * 1000
    let quiet = Date.now() + LIMITS.pushQuietS * 1000
    let results = workerResults(result)
    while (gathering(result) && Date.now() < Math.min(quiet, cap)) {
      await waiter(s, Math.min(quiet, cap) - Date.now(), { kind: "stop", ...hookOf(s) }).promise
      if (inputEnded(s)) break
      if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
      result = core.stopWait(s.data.endpoint!, peek)
      if (workerResults(result) > results) {
        results = workerResults(result)
        quiet = Date.now() + LIMITS.pushQuietS * 1000
      }
    }
    return result
  }

  function onData(s: Conn<Connection>, chunk: Uint8Array) {
    if (s.data.inputEnd) return
    const { lines, tooLong } = s.data.reader.push(chunk)
    for (const line of lines) s.data.queue.push(line)
    if (tooLong) {
      s.data.inputEnd = "too_large"
      wakeConnection(s)
      clearTimeout(s.data.lineTimer)
      s.data.lineTimer = undefined
    }
    pump(s)
    if (tooLong) return endAfterRequests(s)
    if (!s.data.reader.buffered || lines.length) {
      clearTimeout(s.data.lineTimer)
      s.data.lineTimer = undefined
    }
    if (s.data.reader.buffered && !s.data.lineTimer) armLineTimer(s)
  }

  function onEof(s: Conn<Connection>) {
    if (s.data.closed) return
    s.data.inputEnd ??= "eof"
    wakeConnection(s)
    clearTimeout(s.data.lineTimer)
    s.data.lineTimer = undefined
    s.data.eofTimer = setTimeout(() => s.end(), PENDING_GRACE_MS)
    endAfterRequests(s)
  }

  function endAfterRequests(s: Conn<Connection>) {
    if (s.data.closed || s.data.inFlight || s.data.queueHead < s.data.queue.length) return
    clearTimeout(s.data.eofTimer)
    if (s.data.inputEnd === "too_large") {
      write(s, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "request too large", data: { code: "too_large" } } })
    }
    s.end()
  }

  /** a line must end within partialLineMs of its first byte, not counting time the broker itself paused reading */
  function armLineTimer(s: Conn<Connection>) {
    if (partialLineMs <= 0) return
    s.data.lineTimer = setTimeout(() => {
      s.data.lineTimer = undefined
      if (closing || s.data.closed || !s.data.reader.buffered) return
      if (s.data.queueHead < s.data.queue.length) return armLineTimer(s)
      write(s, { jsonrpc: "2.0", id: null, error: { code: -32600, message: "the request line was not finished in time", data: { code: "invalid_params" } } })
      s.end()
    }, partialLineMs)
  }

  function onClose(s: Conn<Connection>) {
    if (s.data.closed) return
    s.data.closed = true
    s.data.hookCalls?.close()
    wakeConnection(s)
    clearTimeout(s.data.lineTimer)
    clearTimeout(s.data.eofTimer)
    connections.delete(s)
    const held = !closing && s.data.waker ? core.hibernateHeld(s.data.waker) : []
    for (const view of held) presenceChanged(view)
    if (!closing) setWaker(s, undefined)
    for (const view of held) wakers?.kick(view.id)
    if (s.data.endpoint && !closing && !s.data.transient && !s.data.lineage) {
      const before = core.whoami(s.data.endpoint).presence
      const settled = core.disconnect(s.data.endpoint, { settle: !s.data.brief })
      wake(s.data.endpoint)
      const view = core.whoami(s.data.endpoint)
      known.set(s.data.endpoint, view.presence)
      if (!s.data.brief && view.presence !== before) notifyFleet({ type: "presence", endpoint: view.address, presence: view.presence })
      if (settled) notifyFleet({ type: "status", endpoint: view.address, status: null })
      if (!s.data.brief || view.presence !== before || settled) bridge?.changed(s.data.endpoint)
    }
    activity()
  }

  /** starts queued lines while fewer than maxPending run; reading pauses while any wait */
  function pump(s: Conn<Connection>) {
    const data = s.data
    while (data.queueHead < data.queue.length && data.inFlight < maxPending && !data.closed && !s.isFinishing) {
      void handleLine(s, data.queue[data.queueHead++]!)
    }
    if (data.queueHead === data.queue.length) {
      data.queue = []
      data.queueHead = 0
      if (!data.closed) s.resume()
    } else if (!data.closed) {
      s.pause()
    }
  }

  async function handleLine(s: Conn<Connection>, line: string) {
    s.data.inFlight++
    try {
      await answer(s, line)
    } catch (error) {
      log(`relay broker: a request failed outside its handler: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`)
    } finally {
      s.data.inFlight--
      pump(s)
      if (s.data.inputEnd) endAfterRequests(s)
    }
  }

  function invalidRequest(s: Conn<Connection>, id: string | number | null, message: string) {
    write(s, { jsonrpc: "2.0", id, error: { code: -32600, message, data: { code: "invalid_params" } } })
  }

  async function answer(s: Conn<Connection>, line: string) {
    if (closing || s.isFinishing) return
    const frame = parseFrame(line)
    if ("refusal" in frame) return write(s, frame.refusal)
    const parsed = frame.value
    if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) return invalidRequest(s, null, "a request is a JSON object")
    const request = parsed as Request
    const hasId = "id" in request
    const id = request.id ?? null
    if (id !== null && typeof id !== "string" && typeof id !== "number") return invalidRequest(s, null, "a request id is a string or a number")
    if (typeof request.method !== "string") return invalidRequest(s, id, "a request needs a method")
    const params = request.params ?? {}
    if (typeof params !== "object" || params === null || Array.isArray(params)) return invalidRequest(s, id, "params is an object")
    pending++
    try {
      const result = await dispatch(s, request.method, params as Record<string, unknown>)
      objFlush()
      if (hasId) write(s, { jsonrpc: "2.0", id, result })
    } catch (error) {
      if (!hasId || closing) return
      if (error instanceof RelayError) {
        const code = error.code === "method_not_found" ? -32601 : error.code === "invalid_params" ? -32602 : -32000
        const detail = request.method.startsWith("obj_") ? objectiveErrorDetail({ ...error.detail, code: error.code }) : error.detail
        const retry = error.retryAfterS
        write(s, {
          jsonrpc: "2.0",
          id,
          error: {
            code,
            message: error.message,
            data: { ...detail, code: error.code, ...(retry !== undefined && Number.isFinite(retry) && retry >= 0 ? { retry_after: retry } : {}) },
          },
        })
      } else {
        log(`relay broker: ${request.method} failed: ${error instanceof Error ? (error.stack ?? error.message) : String(error)}`)
        write(s, { jsonrpc: "2.0", id, error: { code: -32603, message: "internal error" } })
      }
    } finally {
      if (hasId && request.method === "hook") {
        const ends = s.data.hookCalls?.deadline(params)
        if (ends !== undefined) {
          if (s.data.closed || s.data.inputEnd === "eof") hooks.abandoned++
          else if (Date.now() >= ends) hooks.late++
        }
      }
      pending--
      activity()
    }
  }

  function endpointOf(s: Conn<Connection>): string {
    if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
    if (!s.data.endpoint)
      throw new RelayError("unauthorized", s.data.observer ? "this connection only observes: say hello as an agent or the human" : "call hello first")
    core.touch(s.data.endpoint)
    return s.data.endpoint
  }

  function waitSeconds(value: unknown): number {
    if (value === undefined) return 0
    if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw new RelayError("invalid_params", "wait_s must be a number of seconds")
    return Math.min(value, LIMITS.waitMaxS) * 1000
  }

  function checkAttachments(attachments: unknown, s: Conn<Connection>): Attachment[] | undefined {
    if (attachments === undefined) return undefined
    if (!Array.isArray(attachments)) throw new RelayError("invalid_params", "attachments must be a list")
    const roots = attachmentRoots(() => [s.data.cwd, ...(options.roots ?? [])], [homedir, accountHome])
    return attachments.map((attachment: Attachment) => {
      if (attachment?.kind !== "path" || typeof attachment.path !== "string" || !isAbsolute(attachment.path)) {
        throw new RelayError("invalid_params", "an attachment is {kind: path, path: an absolute path}")
      }
      let real: string
      try {
        real = realpathSync(attachment.path)
      } catch {
        throw new RelayError("not_found", `no file at ${attachment.path}`)
      }
      if (!roots.some((root) => real === root || real.startsWith(root.endsWith(sep) ? root : root + sep))) {
        throw new RelayError("invalid_params", `${attachment.path} is outside the sender's working directory and the relay's allowed roots`)
      }
      return { kind: "path", path: real }
    })
  }

  async function internalHookClient(params: HookParams): Promise<RelayClient> {
    const state: Connection = {
      hookDeadline: params.ends,
      reader: new LineReader(MAX_LINE),
      writer: new LineWriter(),
      observer: false,
      watching: false,
      closed: false,
      inFlight: 0,
      queue: [],
      queueHead: 0,
    }
    if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
    const conn = { data: state, end: () => onClose(conn), finish: async () => onClose(conn) } as unknown as Conn<Connection>
    connections.add(conn)
    const table = new Map(params.procs.map((proc) => [proc.pid, proc.start]))
    const request = <T>(method: string, values: object = {}): Promise<T> => {
      if (state.closed) return Promise.reject(new Error("hook connection closed"))
      return hookProcesses.run(table, () => dispatch(conn, method, values as Record<string, unknown>)) as Promise<T>
    }
    return {
      request,
      hello: (hello: object) => request("hello", { protocol: PROTOCOL, capabilities: [LOCAL_ADDRESSES], ...hello }),
      close: () => conn.end(),
      get closed() {
        return state.closed
      },
    } as RelayClient
  }

  async function dispatch(s: Conn<Connection>, method: string, params: Record<string, unknown>): Promise<unknown> {
    const prior = s.data.binding
    const gate = method === "hello" || method === "event" ? Promise.withResolvers<void>() : undefined
    if (gate) s.data.binding = gate.promise
    try {
      if (prior) await prior
      return await prepare(s, method, params)
    } finally {
      if (gate) {
        if (s.data.binding === gate.promise) delete s.data.binding
        gate.resolve()
      }
    }
  }

  async function prepare(s: Conn<Connection>, method: string, params: Record<string, unknown>): Promise<unknown> {
    const { data } = s
    const endpoint = data.endpoint
    const valid = () => {
      if (data.closed || data.endpoint !== endpoint) throw new RelayError("unauthorized", "connection changed during process verification")
    }
    valid()
    const run = () => dispatchNow(s, method, params)
    if ((method === "list" && params.contacts !== true) || method === "peers") {
      if (!data.observer && !endpoint) return await run()
      const plan = core.discoveryPlan()
      if (!plan.size) return await run()
      const rows = await reader.sample([...plan.keys()], method === "list", data.hookDeadline)
      valid()
      const current = core.discoveryPlan()
      for (const pid of rows.keys()) if (current.get(pid) !== plan.get(pid)) rows.delete(pid)
      return await observations.run({ rows }, run)
    }
    let plan: ReturnType<FederatedCore["processPlan"]>
    if (method === "hello") {
      const claim = params.claim as Claim | undefined
      core.checkProcessHint(claim?.process, claim?.process_key)
      core.checkProcessHint(params.process, params.process_key)
      if (typeof params.resume === "string") plan = core.processPlan(params.process, { token: params.resume, hint: params.process_key })
      else if (claim?.harness === "claude-code" && !claim.exact && !claim.ticket && !claim.subagent && !params.observe && !params.human)
        plan = core.processPlan(claim.process, { hint: claim.process_key })
    } else if (method === "event" && data.sessionHook && endpoint && (data.caller !== data.process || (!params.agent && params.kind !== "session_end"))) {
      plan = core.processPlan(data.caller, { endpoint, hint: data.processKey })
    }
    if (!plan) return await run()
    const { pid } = plan
    const rows = await reader.sample([pid], false, data.hookDeadline)
    valid()
    const first = rows.get(pid)
    const hookKey = method === "event" ? data.process : params.transient === true ? (params.claim as Claim | undefined)?.session : undefined
    const confirm =
      !!first &&
      (plan.checkAge || (plan.stored && plan.stored !== first.key) || (plan.merge && (!hookKey || core.hookMayRepair(first, hookKey, sessionPresence()))))
    if (first && (confirm || process.platform === "linux")) {
      const confirmed = (await reader.sample([pid], true, data.hookDeadline)).get(pid)
      if (confirmed?.key !== first.key || confirmed.seconds !== first.seconds || confirmed.pid !== first.pid) rows.delete(pid)
    }
    valid()
    if (data.hookDeadline !== undefined && Date.now() >= data.hookDeadline) rows.clear()
    return await observations.run({ rows, ...(confirm ? { confirmed: pid } : {}) }, run)
  }

  async function dispatchNow(s: Conn<Connection>, method: string, params: Record<string, unknown>): Promise<unknown> {
    if (method === "hello") {
      if (s.data.endpoint || s.data.observer) throw new RelayError("invalid_params", "hello was already called on this connection")
      s.data.legacy = !(Array.isArray(params.capabilities) && params.capabilities.includes(LOCAL_ADDRESSES))
      s.data.agentSearch = Array.isArray(params.capabilities) && params.capabilities.includes(AGENT_SEARCH)
      if (params.protocol !== PROTOCOL) throw new RelayError("invalid_params", `this broker speaks ${PROTOCOL}`)
      if (params.transient === true) {
        if (params.human === true || params.observe === true || params.resume !== undefined) {
          throw new RelayError("invalid_params", "a hook connection claims an agent endpoint: transient does not go with human, observe or resume")
        }
        const join = params.join
        if (join !== undefined && (typeof join !== "object" || join === null || Array.isArray(join)))
          throw new RelayError("invalid_params", "join is {handle?, under?}")
        const under = (join as { under?: unknown } | undefined)?.under
        const broker = brokerInfo()
        const before = join === undefined ? core.claimViews(params.claim) : new Map(core.list({ all: true }).map((view) => [view.id, view]))
        let joinedOff: { from: string; retired: string } | undefined
        const claim = (params.claim ?? {}) as Claim
        const { endpoint, subagent, created, rehomed, handedOff, merge, admitted } = sessionOperation((probe) =>
          join === undefined
            ? core.claim(claim, { transient: true, probe })
            : {
                endpoint: core.joinSession(
                  claim,
                  (join as { handle?: unknown }).handle,
                  under,
                  (moved) => {
                    joinedOff = moved
                  },
                  probe,
                ),
                subagent: undefined,
                created: undefined,
                rehomed: undefined,
                handedOff: joinedOff,
              },
        )
        s.data.sessionHook = !claim.exact && !claim.subagent && !claim.ticket
        s.data.endpoint = endpoint.id
        s.data.transient = true
        const key = (params.claim as Claim | undefined)?.process
        if (typeof key === "string") {
          s.data.caller = key
          s.data.process = admitted ?? key
        }
        if (typeof claim.session === "string") s.data.callerSession = claim.session
        s.data.reportEpoch = subagent || inputEnded(s) ? null : core.reportEpoch(endpoint.id, claim, admitted, true)
        if (typeof claim.process_key === "string") s.data.processKey = claim.process_key
        if (typeof claim.harness_session === "string") s.data.harnessSession = claim.harness_session
        const was = before.get(endpoint.id)?.address
        if (join !== undefined && !merge) membership(endpoint, core.sessionOf(endpoint.id), true, was?.slice(was.lastIndexOf("/") + 1))
        if (rehomed) membership(endpoint, core.sessionOf(endpoint.id), true, rehomed.from)
        if (handedOff) handOver(s, endpoint, handedOff)
        const tookOver = join !== undefined && [...before.values()].some((view) => view.id !== endpoint.id && view.address === endpoint.address)
        if (rehomed || handedOff || tookOver || (under !== undefined && before.get(endpoint.id)?.parent !== endpoint.parent)) bridge?.resync()
        else if ((before.get(endpoint.id)?.presence ?? known.get(endpoint.id) ?? "offline") !== endpoint.presence) presenceChanged(endpoint)
        else bridge?.sourceChanged?.(endpoint)
        return {
          endpoint,
          ...(subagent ? { subagent, ...(created ? { created } : {}) } : {}),
          capabilities: helloCapabilities(),
          server_time: new Date().toISOString(),
          limits: wireLimits({ ...LIMITS, ...core.rates, ...(options.objectivesProvider?.limits() ?? core.objectives.limits) }),
          preamble: PREAMBLE,
          broker,
        }
      }
      if (params.observe === true) {
        if (params.ticket !== undefined) {
          const holder = core.wakeTicketHolder(params.ticket)
          if (!holder) throw new RelayError("unauthorized", "the wake ticket is unknown or spent")
          s.data.ticket = params.ticket as string
          return bindLineage(s, holder, params, true)
        }
        const self = params.self === undefined ? null : core.placeLineage(params.self, undefined, params.harness_session)
        if (params.grant !== undefined) {
          if (!core.grantBinds(params.grant, self)) throw new RelayError("unauthorized", GRANT_UNBOUND)
          return { ...bindLineage(s, self!, params, true), grant_bound: true }
        }
        if (self) return bindLineage(s, self, params, true)
        s.data.observer = true
        s.data.plainObserver = ["self", "lineage", "grant", "ticket", "claim"].every((key) => params[key] === undefined)
        if (params.lineage !== undefined) s.data.lineage = core.placeLineage(params.lineage, undefined, params.harness_session) ?? undefined
        return {
          endpoint: null,
          capabilities: helloCapabilities(),
          server_time: new Date().toISOString(),
          limits: wireLimits({ ...LIMITS, ...core.rates, ...(options.objectivesProvider?.limits() ?? core.objectives.limits) }),
          preamble: PREAMBLE,
          broker: brokerInfo(),
        }
      }
      const instance = params.instance
      if (instance !== undefined && (typeof instance !== "string" || !INSTANCE.test(instance)))
        throw new RelayError("invalid_params", "instance is an id of letters, digits, . _ : -")
      if (instance !== undefined && superseded.has(instance)) throw new RelayError("superseded", "a newer tool surface of this session took over its endpoint")
      const claim = params.claim as Claim | undefined
      if (params.human === true && params.resume === undefined && params.lineage !== undefined) {
        const placed = core.placeLineage(params.lineage, undefined, params.harness_session)
        if (placed) {
          s.data.terminal = params.tty === true
          return bindLineage(s, placed, params)
        }
      } else if (params.human !== true && params.resume === undefined && claim?.process === undefined && typeof claim?.handle === "string") {
        const handle = claim.exact === true && claim.subagent == null ? (core.exactAlias(claim.handle)?.handle ?? claim.handle) : claim.handle
        const placed = claim.lineage === undefined ? null : core.placeLineage(claim.lineage, handle)
        if (placed && (claim.grant === undefined || core.grantBinds(claim.grant, placed))) {
          return bindLineage(s, placed, { cwd: claim.cwd, ...params }, params.self !== undefined && core.placeLineage(params.self, handle) === placed)
        }
      }
      let token: string | undefined
      let endpoint: EndpointView
      let handedOff: { from: string; retired: string } | undefined
      let surface: Surface | undefined
      let tookOver = false
      const broker = brokerInfo()
      const before =
        params.resume === undefined ? core.claimViews(params.human === true ? undefined : params.claim, params.human === true) : new Map<string, EndpointView>()
      if (typeof params.resume === "string") {
        const token = params.resume
        const resumed = sessionOperation((probe) => ({ endpoint: core.resume(token, params, probe) }))
        endpoint = resumed.endpoint
        s.data.reportEpoch = core.reportEpoch(endpoint.id, params, resumed.admitted)
        if (typeof params.process_key === "string") s.data.processKey = params.process_key
        if (typeof params.harness_session === "string") s.data.harnessSession = params.harness_session
        if (instance !== undefined && endpoint.kind === "agent")
          surface = {
            process: resumed.admitted ?? (typeof params.process === "string" ? params.process : core.processOf(endpoint.id)),
            harness_session: typeof params.harness_session === "string" ? params.harness_session : null,
          }
      } else if (params.human === true) {
        s.data.tty = params.tty === true
        endpoint = core.claimHuman(s.data.tty)
      } else {
        const claim = (params.claim ?? {}) as Claim
        const claimed = sessionOperation((probe) =>
          core.claim(claim, {
            probe,
            self: params.self,
            ...(instance !== undefined ? { instance } : {}),
            surfaces: (endpoint) => surfacesOf(s, endpoint),
            holders: (process, session) => holdersOf(s, process, session),
          }),
        )
        if (typeof claim.harness_session === "string") s.data.harnessSession = claim.harness_session
        if (typeof claim.process_key === "string") s.data.processKey = claim.process_key
        s.data.holder = typeof claim.grant === "string" || typeof claim.ticket === "string"
        endpoint = claimed.endpoint
        token = claimed.token
        s.data.reportEpoch = core.reportEpoch(endpoint.id, claim, claimed.admitted)
        handedOff = claimed.handedOff
        tookOver = claimed.superseded === true
        if (instance !== undefined && claim.exact !== true && claim.subagent === undefined && endpoint.kind === "agent")
          surface = {
            process: claimed.admitted ?? (typeof claim.process === "string" ? claim.process : null),
            harness_session: typeof claim.harness_session === "string" ? claim.harness_session : null,
          }
        if (claimed.linkRefused) {
          const { under, code, message } = claimed.linkRefused
          log(
            `relay broker: ${endpoint.address} is not linked under ${under} (${code}: ${message}); it stays a root${bridge ? " and is tried again as the hub's endpoints arrive" : ""}`,
          )
        }
      }
      s.data.endpoint = endpoint.id
      if (surface && typeof instance === "string") s.data.surface = { ...surface, instance }
      if (tookOver) supersede(s, endpoint, surface?.process ?? undefined)
      if (handedOff) {
        handOver(s, endpoint, handedOff)
        bridge?.resync()
      }
      s.data.human = endpoint.kind === "human"
      s.data.brief = params.brief === true
      s.data.cwd = typeof params.cwd === "string" ? params.cwd : (endpoint.cwd ?? undefined)
      const was = before.get(endpoint.id)
      const moved = (was?.presence ?? known.get(endpoint.id) ?? "offline") !== endpoint.presence || (was !== undefined && was.address !== endpoint.address)
      known.set(endpoint.id, endpoint.presence)
      if (!s.data.brief && moved) {
        notifyFleet({ type: "presence", endpoint: endpoint.address, presence: endpoint.presence, harness: endpoint.harness, labels: endpoint.labels })
      }
      if (!s.data.brief || moved) bridge?.changed(endpoint.id)
      else bridge?.sourceChanged?.(endpoint)
      return {
        endpoint,
        ...(token ? { token } : {}),
        capabilities: helloCapabilities(),
        server_time: new Date().toISOString(),
        limits: wireLimits({ ...LIMITS, ...core.rates, ...(options.objectivesProvider?.limits() ?? core.objectives.limits) }),
        preamble: PREAMBLE,
        broker,
      }
    }
    if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
    if (options.hook && (method === "hook" || method === "hook_commit")) {
      if (!s.data.plainObserver) throw new RelayError("unauthorized", "hook requires a plain observer")
      s.data.hookCalls ??= new HookCalls(
        () => s.data.closed,
        (ends) => write(s, { jsonrpc: "2.0", method: "hook_deadline", params: { ends } }),
        internalHookClient,
      )
      return method === "hook" ? s.data.hookCalls.run(options.hook, validateHook(params)) : s.data.hookCalls.commit(params)
    }
    if (s.data.ticket !== undefined && core.wakeTicketHolder(s.data.ticket) !== s.data.endpoint)
      throw new RelayError("unauthorized", "the wake ticket is spent: its run ended")
    if (s.data.observer && OBSERVER_METHODS.has(method)) return observe(s, method, params)
    if (s.data.observer && SCOPE_METHODS.has(method) && (s.data.lineage || method === "why")) return scope(s, method, params)
    if (s.data.transient && SCOPE_METHODS.has(method)) throw new RelayError("scope_refused", "a hook connection cannot read or change scopes, groups or grants")
    if (method.startsWith("obj_")) {
      if (!s.data.observer && !s.data.endpoint) throw new RelayError("unauthorized", "call hello first")
      if (s.data.transient) throw new RelayError("unauthorized", "a hook connection only posts activity and status")
      return await objectives(s, method, params)
    }
    const me = endpointOf(s)
    if (s.data.transient && !TRANSIENT_METHODS.has(method)) throw new RelayError("unauthorized", "a hook connection only posts activity and status")
    if (OBSERVER_METHODS.has(method)) return observe(s, method, params)
    if (SCOPE_METHODS.has(method)) return scope(s, method, params)
    switch (method) {
      case "first_tool_call": {
        if (
          s.data.lineage ||
          s.data.human ||
          s.data.brief ||
          inputEnded(s) ||
          s.data.reportEpoch == null ||
          (s.data.surface && superseded.has(s.data.surface.instance))
        )
          throw new RelayError("unauthorized", "only the current agent session reports its tool calls")
        return core.firstToolCall(me, s.data.reportEpoch, s.data.harnessSession, params)
      }
      case "whoami":
        return s.data.transient ? core.whoami(me) : { ...core.whoami(me), ...core.peekState(me), ...core.linkPendingOf(me) }
      case "peek_turn":
        if (!s.data.transient || !core.hookOwns(me, s.data.process))
          throw new RelayError("unauthorized", "only a hook of the endpoint's own harness process posts digest turns")
        return core.peekTurn(me, { role: params.role, text: params.text })
      case "send":
      case "ask": {
        for (const field of SERVER_FIELDS) if (field in params) throw new RelayError("invalid_params", `${field} is set by the relay, not the sender`)
        loadPolicy()
        if (policyError) throw new RelayError("policy_refused", policyError)
        const attachments = checkAttachments(params.attachments, s)
        const topic = [params.to].flat().find(isTopicAddress)
        if (topic !== undefined) throw new RelayError("invalid_params", `${String(topic).trim()} is a topic: use publish`)
        const send: SendParams = { ...(params as unknown as SendParams), ...(attachments ? { attachments } : {}) }
        if (method === "ask") send.kind = "request"
        const origin: JudgeOrigin = s.data.tty === undefined ? {} : { tty: s.data.tty, ...(atTerminal(s) ? {} : { unverified: true }) }
        let result: SendResult
        try {
          result = await judge.send(me, send, origin, deliver)
        } catch (error) {
          if (!s.data.agentSearch || !(error instanceof SendTargetMiss)) throw error
          let candidates: AgentCandidate[]
          try {
            candidates = core.sendCandidates(me, error.target, origin.unverified === true, s.data.legacy === true)
          } catch {
            throw error
          }
          if (!candidates.length) throw error
          throw new RelayError(error.code, agentNotFoundMessage(error.target, candidates), undefined, { code: error.code, candidates })
        }
        if (method === "send" || result.held || result.queued) return result
        return awaitReply(s, result.id, waitSeconds(params.wait_s), result)
      }
      case "publish": {
        for (const field of SERVER_FIELDS) if (field in params) throw new RelayError("invalid_params", `${field} is set by the relay, not the sender`)
        if ("to" in params) throw new RelayError("invalid_params", "a publish names its topic, not to")
        if (!isTopicAddress(params.topic)) throw new RelayError("invalid_params", "topic is local/#<name> or <org>/#<name>")
        if (/#obj\./.test(String(params.topic))) throw new RelayError("invalid_params", "objectives topics are published by the relay alone")
        loadPolicy()
        if (policyError) throw new RelayError("policy_refused", policyError)
        if (globalTopic(params.topic)) {
          const limited = core.sendToLimits(me)
          if (limited) throw new RelayError("policy_refused", limited)
          return forwardTopic(s, method, params).then((result) => {
            core.recordPublish(me, params, result as PublishResult)
            return result
          })
        }
        const attachments = checkAttachments(params.attachments, s)
        const { topic, ...rest } = params
        const send = { ...(rest as unknown as Omit<SendParams, "to">), to: String(topic), ...(attachments ? { attachments } : {}) } as SendParams
        const origin = s.data.tty === undefined ? {} : { tty: s.data.tty, ...(atTerminal(s) ? {} : { unverified: true }) }
        const audience = core.topicAudience(me, topic, s.data.tty !== undefined && !atTerminal(s))
        const judged: Deliver = async (from, sent, at) => publishNow(from, sent, at, audience) as unknown as SendResult
        return publishWire(await judge.send(me, send, origin, judged), String(topic))
      }
      case "subscribe": {
        const objTarget = objTopic(s, params.topic)
        if (objTarget) {
          const subbed = (
            options.objectivesProvider || objTarget.org
              ? await objSub(s, objTarget, true, params.replay)
              : core.objCall(objActor(s), "obj_subscribe", {
                  topic: String(params.topic).trim(),
                  on: true,
                  ...(params.replay !== undefined ? { replay: params.replay } : {}),
                })
          ) as { events?: unknown[] }
          const replay = params.replay === true ? 20 : typeof params.replay === "number" ? Math.min(100, Math.max(0, Math.floor(params.replay))) : 0
          const events = !replay ? [] : (subbed.events ?? [])
          return { topic: String(params.topic).trim(), cursor: 0, replayed: events.length, ...(events.length ? { events } : {}) }
        }
        if (globalTopic(params.topic)) return forwardTopic(s, method, params)
        loadPolicy()
        if (policyError && params.replay !== undefined && params.replay !== false) throw new RelayError("policy_refused", policyError)
        const subscribed = core.subscribe(me, { topic: params.topic, replay: params.replay }, (from, to) => judge.crosses(from, to))
        if (subscribed.seqs.length) wake(me)
        return wireSubscribed(subscribed)
      }
      case "unsubscribe":
        {
          const objTarget = objTopic(s, params.topic)
          if (objTarget) return { unsubscribed: !((await objSub(s, objTarget, false)) as { subscribed: boolean }).subscribed }
        }
        if (globalTopic(params.topic)) return forwardTopic(s, method, params)
        return core.unsubscribe(me, { topic: params.topic })
      case "mute":
        {
          const objTarget = objTopic(s, params.topic)
          if (objTarget) {
            if (typeof params.muted !== "boolean") throw new RelayError("invalid_params", "muted is true or false")
            await objSub(s, objTarget, !params.muted)
            return { topic: String(params.topic).trim(), muted: params.muted }
          }
        }
        if (globalTopic(params.topic)) return forwardTopic(s, method, params)
        return core.mute(me, { topic: params.topic, muted: params.muted })
      case "holds":
        return { holds: judge.holds(optional(reviewer(s, params), "state")) }
      case "hold_show":
        return judge.show(required(reviewer(s, params), "id"))
      case "hold_release": {
        const id = required(reviewer(s, params), "id")
        loadPolicy()
        if (policyError) throw new RelayError("policy_refused", policyError)
        let origin: JudgeOrigin | undefined
        let attempt: ReturnType<typeof askAttempt>
        try {
          const released = await judge.release(id, { redacted: params.redacted === true, by: core.addressOf(me) }, (from, send, at) => {
            origin = at
            if (at.objectives && (!at.obj?.comment || (objProvider && !at.obj.to))) {
              const saved = objHold(id)
              if (!saved) throw new RelayError("unavailable", "this hold can only be refused because its Objectives record is missing")
              if ("comment" in saved) at.obj = saved
            }
            if (!objProvider && at.obj) attempt = askAttempt(at.obj)
            return deliver(from, send, at)
          })
          await objHoldReleased(id, released, origin)
          return released
        } finally {
          if (attempt) objAttempts.delete(attempt)
        }
      }
      case "hold_refuse": {
        const reason = required(reviewer(s, params), "reason")
        if (reason.length > LIMITS.noteChars) throw new RelayError("invalid_params", `reason takes at most ${LIMITS.noteChars} characters`)
        const id = required(params, "id")
        const refused = judge.refuse(id, stripControl(reason), core.addressOf(me))
        await objHoldRefused(id)
        return refused
      }
      case "ask_wait": {
        if (typeof params.id !== "string") throw new RelayError("invalid_params", "id is the request's message id")
        return awaitReply(s, params.id, waitSeconds(params.wait_s))
      }
      case "inbox": {
        const query = compact({ after: params.after as number | undefined, limit: params.limit as number | undefined })
        const read = () => {
          const me = s.data.endpoint!
          return params.offer === true
            ? core.offer(me, { ...query, subagents: s.data.waker === me, ...(s.data.ticket !== undefined ? { holdS: TICKET_HOLD_S } : {}) })
            : { messages: core.inbox(me, query) }
        }
        const waitMs = waitSeconds(params.wait_s)
        if (waitMs > 0 && inputEnded(s)) return { messages: [], next: query.after ?? 0, ...(params.offer === true ? { hold: null } : {}) }
        const deadline = Date.now() + waitMs
        let page = read()
        while (!page.messages.length && Date.now() < deadline) {
          await waiter(s, deadline - Date.now(), { kind: "inbox", after: params.offer === true ? 0 : (query.after ?? 0) }).promise
          if (inputEnded(s)) break
          if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
          page = read()
        }
        const { messages } = page
        return { ...page, next: messages.length ? messages[messages.length - 1]!.seq : (query.after ?? 0) }
      }
      case "ack":
        return { acked: core.ack(me, params.seqs) }
      case "title": {
        const view = core.title(me, params.text)
        bridge?.changed(me)
        return view
      }
      case "title_infer": {
        const changed = core.inferTitle(me, params, hookOf(s))
        if (changed) bridge?.changed(me)
        return { changed }
      }
      case "subagent_title": {
        const changed = core.subagentTitle(me, params, hookOf(s))
        if (changed) bridge?.changed(changed)
        return { changed: changed !== null }
      }
      case "wake": {
        if (s.data.lineage && !s.data.own) throw new RelayError("unauthorized", "only the endpoint's own session says how it wakes")
        if (params.ref !== undefined && params.ref !== null && !s.data.holder)
          throw new RelayError("unauthorized", "only a spawn holding its worker, by the grant it spent or a wake ticket, gives a durable ref")
        if (params.ref !== undefined && params.ref !== null && !wakers?.known(SPAWN_PROVIDER))
          throw new RelayError("invalid_params", `no waker ${SPAWN_PROVIDER} is configured: this broker cannot hold a spawn durably`)
        const changed = core.setWake(me, params.via, { ...hookOf(s), ref: params.ref })
        setWaker(s, params.via !== "none" && core.whoami(me).wake === params.via ? me : undefined)
        if (changed) wakers?.kick(me)
        if (!presenceMoved(me) && changed) bridge?.changed(me)
        if (changed) {
          subagentsMoved(me)
          release(me)
        }
        return { changed }
      }
      case "rename": {
        const renamed = core.rename(actorOf(s), {
          ...(params.endpoint !== undefined ? { endpoint: params.endpoint } : {}),
          handle: params.handle,
          ...(params.take_over !== undefined ? { take_over: params.take_over } : {}),
        })
        membership(renamed.endpoint, renamed.session, true, renamed.from)
        if (renamed.retired) bridge?.resync()
        return renamed.endpoint
      }
      case "relink": {
        const relinked = core.relink(actorOf(s), {
          ...(params.dry_run !== undefined ? { dry_run: params.dry_run } : {}),
          ...(params.live !== undefined ? { live: params.live } : {}),
        })
        for (const pair of relinked.relinked) if (pair.retired) handOver(s, core.whoami(pair.endpoint), { from: pair.from, retired: pair.retired })
        if (relinked.relinked.some((pair) => pair.retired)) bridge?.resync()
        return relinked
      }
      case "adopt": {
        const actor = actorOf(s)
        loadPolicy()
        if (policyError && actor.kind === "endpoint" && s.data.terminal !== true) throw new RelayError("policy_refused", policyError)
        const adopted = await core.adopt(
          actor,
          { endpoint: params.endpoint, ...(params.parent !== undefined ? { parent: params.parent } : {}) },
          {
            tty: actor.kind === "endpoint" && s.data.terminal === true,
            send: (from: string, send: SendParams, origin: { link: "session" | "self" }) => {
              loadPolicy()
              if (policyError) throw new RelayError("policy_refused", policyError)
              return judge.send(from, send, { tty: false, ...origin }, deliver)
            },
          },
        )
        bridge?.resync()
        return adopted
      }
      case "link_accept": {
        const linked = core.linkAccept(actorOf(s), { id: params.id })
        bridge?.resync()
        return linked
      }
      case "unlink": {
        const unlinked = core.unlink(actorOf(s), params.endpoint !== undefined ? { endpoint: params.endpoint } : {})
        bridge?.resync()
        return unlinked
      }
      case "agents":
        if (actorOf(s).kind !== "human") throw new RelayError("unauthorized", "only the human lists the local agents' facts")
        return { agents: core.localAgents() }
      case "hibernate": {
        const known = { known: (provider: string) => wakers?.known(provider) ?? false }
        const set = { wake: params.wake, ref: params.ref, eta_s: params.eta_s }
        if (params.all !== undefined && params.all !== true) throw new RelayError("invalid_params", "all is true or absent")
        if (params.all === true && params.endpoint !== undefined) throw new RelayError("invalid_params", "all names no endpoint")
        if (params.id !== undefined && params.endpoint === undefined) throw new RelayError("invalid_params", "id goes with endpoint")
        const result =
          params.all === true
            ? core.hibernateAll(actorOf(s), set, known)
            : core.hibernate(
                actorOf(s),
                { ...(params.endpoint !== undefined ? { endpoint: params.endpoint } : {}), ...(params.id !== undefined ? { id: params.id } : {}), ...set },
                known,
              )
        const views = "endpoints" in result ? result.endpoints : [result.endpoint]
        for (const view of views) presenceChanged(view)
        const mirrored = await mirrorBarrier(views.map((view) => view.id))
        for (const view of views) wakers?.kick(view.id)
        return { ...result, mirrored }
      }
      case "machine_wake": {
        if (actorOf(s).kind !== "human") throw new RelayError("unauthorized", "only the human sets this machine's waker")
        if (!bridge?.machineWake) throw new RelayError("unavailable", "this broker has no hub link: the machine waker lives on the hub")
        if (params.url !== null && typeof params.url !== "string") throw new RelayError("invalid_params", "url is an https URL, or null to clear it")
        if (params.secret !== undefined && typeof params.secret !== "string") throw new RelayError("invalid_params", "secret is a string")
        return bridge.machineWake({ url: params.url, ...(params.secret !== undefined ? { secret: params.secret } : {}) })
      }
      case "leave": {
        const left = core.leaveSession(actorOf(s), params.endpoint !== undefined ? { endpoint: params.endpoint } : {})
        for (const c of connections) {
          if (c.data.endpoint !== left.endpoint.id) continue
          c.data.sessionHook = false
          if (!c.data.transient && !c.data.lineage && c !== s) c.end()
        }
        membership(left.endpoint, left.session, false)
        return left.endpoint
      }
      case "status": {
        core.status(me, params.state, params.note)
        const view = core.whoami(me)
        if (params.state === "done" && core.wakesRoot(me)) wake(me)
        notifyFleet({ type: "status", endpoint: view.address, status: view.status })
        bridge?.changed(me)
        return view
      }
      case "event": {
        const wake = core.whoami(me).wake
        if (s.data.sessionHook) loadPolicy()
        const row = s.data.sessionHook
          ? sessionOperation((probe) => ({
              row: core.event(me, params, {
                ...hookOf(s),
                probe,
                ...(s.data.caller ? { caller: s.data.caller } : {}),
                ...(s.data.callerSession ? { callerSession: s.data.callerSession } : {}),
                ...(s.data.processKey ? { processKey: s.data.processKey } : {}),
              }),
              endpoint: core.whoami(me),
            })).row
          : core.event(me, params, hookOf(s))
        notifyFleet({ type: "activity", ...row })
        bridge?.activity(me, row)
        const after = core.whoami(me)
        if ((known.get(me) ?? "offline") !== after.presence) presenceChanged(after)
        else if (after.wake !== wake) bridge?.changed(me)
        else bridge?.sourceChanged?.(after)
        return row
      }
      case "inject": {
        const waitMs = waitSeconds(params.wait_s)
        const options = {
          stop: params.stop === true,
          count: params.count === true,
          holdUnread: params.hold_unread === true,
          directives: params.directives === true,
          pushNow: params.push_now === true,
          promptOnly: params.prompt_only === true,
          wake: waitMs > 0 && params.stop !== true && params.count !== true,
          ...hookOf(s),
        }
        if (options.wake && inputEnded(s)) {
          const { waiting, awaiting: _, ...result } = core.inject(me, { ...options, count: true })
          return { ...result, more: waiting ?? 0 }
        }
        const deadline = Date.now() + (options.wake ? waitMs : 0)
        let result = core.inject(s.data.endpoint!, options)
        while (!result.offered.length && Date.now() < deadline) {
          await waiter(s, deadline - Date.now(), { kind: "inject", promptOnly: options.promptOnly, ...hookOf(s) }).promise
          if (inputEnded(s)) break
          if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
          result = core.inject(s.data.endpoint!, options)
        }
        return result
      }
      case "stop_wait": {
        const waitMs = waitSeconds(params.wait_s)
        const options = { ...hookOf(s), ...(typeof params.prompts === "number" ? { prompts: params.prompts } : {}) }
        if (waitMs === 0) return core.stopWait(me, options)
        const deadline = Date.now() + waitMs
        const peek = { ...options, peek: true }
        let result = core.stopWait(s.data.endpoint!, peek)
        const idle = (r: StopWaitResult) =>
          !r.messages.length && !r.more && r.workers.length + r.starting > 0 && r.pushes_left > 0 && !r.prompted && !r.wakeable
        while (idle(result) && Date.now() < deadline) {
          await waiter(s, Math.min(STOP_RECHECK_MS, deadline - Date.now()), { kind: "stop", ...hookOf(s) }).promise
          if (inputEnded(s)) break
          if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
          result = core.stopWait(s.data.endpoint!, peek)
        }
        if (!inputEnded(s)) result = await gather(result, peek, s)
        if (!inputEnded(s)) return core.stopWait(s.data.endpoint!, options)
        const { others_shown = 0, ...rest } = result
        return { ...rest, messages: [], offered: [], hold: null, more: workerResults(result), others: result.others + others_shown }
      }
      case "prompted": {
        const prompted = core.prompted(me, {
          ...hookOf(s),
          ...(typeof params.session_id === "string" ? { sessionId: params.session_id } : {}),
          ...(params.steer === true && typeof params.session_id === "string" ? { steerSession: params.session_id } : {}),
        })
        if (prompted) wake(me)
        const tldr = prompted && typeof params.tldr_every === "number" && core.tldrDue(me, params.tldr_every)
        return { prompted, ...(tldr ? { tldr } : {}) }
      }
      case "injected":
        if (params.pending_stop !== undefined) core.pendingStop(me, params.pending_stop, hookOf(s))
        return {
          injected: core.injected(params.seqs, params.hold, { endpoint: me, read: params.read, deferred: params.deferred === true }),
          ...(params.stop === true ? { held: core.stopHeld(me, hookOf(s)) } : {}),
          ...(params.push === true ? { pushed: core.pushed(me, params.read, hookOf(s)) } : {}),
          ...(params.nudged !== undefined ? { nudged: core.nudged(me, params.nudged, hookOf(s)) } : {}),
          ...(params.restated !== undefined ? { restated: core.restated(me, params.restated, params.read, hookOf(s)) } : {}),
          ...(params.preamble === true ? { briefed: core.briefed(me, hookOf(s)) } : {}),
          ...(params.intro === true ? { introduced: core.introduced(me, hookOf(s)) } : {}),
        }
      case "message":
        return { message: core.delivered(me, params.id) ?? (params.member === true ? core.threadMessage(me, params.id) : null) }
      case "receipts":
        return core.receipts(me, params.id)
    }
    throw new RelayError("method_not_found", `no method ${method}`)
  }

  /** a send as `from` to local endpoints or, through the bridge, other machines; wakes the recipients and tells the watchers */
  const deliver: Deliver = async (from, send, at) => {
    const { tty, unverified, machine, obj } = at
    const origin = compact({ tty, unverified, machine })
    if (isTopicAddress(send.to)) return publishNow(from, send, at) as unknown as SendResult
    let result: SendResult
    const remote = remoteSend(core, send.to)
    if (remote) {
      if (!bridge)
        throw new RelayError("not_found", `no endpoint ${[send.to].flat().join(", ")}: this broker is not linked to a hub (${CLI_NAME} cloud enable)`)
      result = await bridge.forward(from, send, origin, at.release?.forwarding)
      at.release?.resolve()
    } else {
      try {
        result = core.send(from, send, at)
      } catch (error) {
        if (!obj?.comment || error instanceof RelayError) throw error
        throw new RelayError("unavailable", "the broker could not store the ask")
      }
    }
    if (obj && send.kind === "request" && !result.held) {
      const { comment, to } = obj
      const existing = remote || result.duplicate
      let queued = !existing
      // The bridge has already sent the request even if local registration fails.
      if (remote && comment) at.recordedAsk = result.id
      // A forward or an older broker can leave an existing request without its tag or ask.
      if (existing)
        db.transaction(() => {
          db.all(
            `UPDATE messages SET via = ?, obj = ? WHERE id = ? AND obj IS NULL AND via IS NULL`,
            obj.via,
            obj.obj ? JSON.stringify(obj.obj) : null,
            result.id,
          )
          if (!comment) return
          if (objProvider) queued = core.objQueueDeliveredAsk(comment, result.id, to)
          else core.objectives.askSent(comment, { message: result.id, to })
        })
      if (!remote && comment) at.recordedAsk = result.id
      if (objProvider && comment) {
        cancelAskErrorRetries(comment)
        if (queued) dispatchAsk(result.id)
      }
    }
    if (!result.duplicate && !remote)
      judge.notifyAfterSend(!!at.recordedAsk, () =>
        bridge?.local?.({
          id: result.id,
          thread: result.thread,
          kind: send.kind ?? "message",
          from,
          to: result.deliveries.map((d) => d.endpoint),
          at: (options.now ?? Date.now)(),
        }),
      )
    if (!result.duplicate && !result.queued)
      judge.notifyAfterSend(!!at.recordedAsk, () => {
        for (const delivery of result.deliveries) wake(delivery.endpoint)
        notifyFleet({
          type: "message",
          id: result.id,
          thread: result.thread,
          kind: send.kind ?? "message",
          from: core.addressOf(from),
          to: result.deliveries.map((d) => d.address),
          hop: result.hop,
        })
      })
    return result
  }

  /** a publish to a local topic: the core fans it out, then each subscriber is woken and the watchers told */
  /** `audience`, the subscribers the judge saw: another one across a boundary it enforces is refused, as it was never judged for */
  function publishNow(from: string, send: SendParams, origin: JudgeOrigin, audience?: Set<string>): Published {
    const result = core.publish(from, send, origin, audience ? (to) => audience.has(to) || !judge.crosses(from, to) : undefined)
    if (!result.duplicate) {
      for (const delivery of result.deliveries) wake(delivery.endpoint)
      notifyFleet({
        type: "message",
        id: result.id,
        thread: result.thread,
        kind: send.kind ?? "message",
        from: core.addressOf(from),
        to: result.deliveries.map((d) => d.address),
        hop: result.hop,
        via: result.topic,
      })
    }
    return result
  }

  /** an objectives topic (`local/#obj.<space>[.<n>]`) the subscribe methods map to `obj_subscribe`, or null for any other topic */
  /** a SPEC 20 subscribe, unsubscribe or mute on an objectives topic, as `obj_subscribe` of the provider */
  function objSub(
    s: Conn<Connection>,
    target: { item?: string; space?: string; topic?: string; org?: true },
    on: boolean,
    replay?: unknown,
  ): Promise<unknown> | unknown {
    if (target.org) return forwardObj(s, "obj_subscribe", { topic: target.topic, on, ...(replay !== undefined ? { replay } : {}) }, "topic")
    const provider = options.objectivesProvider
    if (provider)
      return principalsFresh().then(() =>
        provider.call(core.objProviderCaller(objActor(s)), "obj_subscribe", {
          ...target,
          on,
          ...(replay !== undefined ? { replay } : {}),
        }),
      )
    return core.objCall(objActor(s), "obj_subscribe", { ...target, on })
  }

  function objTopic(s: Conn<Connection>, address: unknown): { item?: string; space?: string; topic?: string; org?: true } | null {
    if (typeof address !== "string" || !isTopicAddress(address)) return null
    const ref = parseTopic(address, ["me", "local", core.user])
    if (!ref.name.startsWith("obj.")) return null
    if (ref.org !== null) return { topic: address.trim(), org: true }
    if (options.objectivesProvider) return { topic: address.trim() }
    const target = core.objectives.topicTarget(core.objCaller(objActor(s)), ref.name)
    if (!target) throw new RelayError("not_found", `no topic ${address.trim()}`)
    return target
  }

  type ProviderSend = NonNullable<ReturnType<FederatedCore["objProviderSend"]>>
  type ProviderGrant = Parameters<FederatedCore["objProviderGrantLive"]>[0]
  type Finish = { target: string; home: string; caller: string; key: string; expected_op: string; result: unknown }
  /** where an objectives send reports back: the local engine, or the external provider through its host methods */
  function objSink(operation?: ProviderSend): {
    askSent(comment: string, r: { message: string; to?: string | undefined } | { error: string }): Promise<unknown> | undefined
    chatUnsend(chat: string, seq: number): Promise<unknown> | undefined
    chatSent(chat: string, seq: number): Promise<unknown> | undefined
    idemStore(caller: string, clientId: unknown, result: Record<string, unknown> | null): void
  } {
    if (!options.objectivesProvider)
      return {
        askSent: (comment, r) => {
          core.objectives.askSent(comment, r)
          return undefined
        },
        chatUnsend: (chat, seq) => {
          core.objectives.chatUnsend(chat, seq)
          return undefined
        },
        chatSent: (chat, seq) => {
          core.objectives.chatSent(chat, seq)
          return undefined
        },
        idemStore: (caller, clientId, result) => core.objectives.idemStore(caller, clientId, result),
      }
    return {
      askSent: (comment, r) => {
        if ("message" in r) {
          const queued = core.objQueueDeliveredAsk(comment, r.message, r.to)
          cancelAskErrorRetries(comment)
          if (queued) dispatchAsk(r.message)
          return registrationWaiters.get(r.message)?.promise
        }
        return providerJob("obj_ask_sent", { comment, ...r })
      },
      chatUnsend: (chat, seq) => providerJob("obj_chat_unsend", { chat, seq }),
      chatSent: (chat, seq) => providerJob("obj_chat_sent", { chat, seq }),
      idemStore: (caller, clientId, result) => {
        if (typeof clientId !== "string") return
        if (operation) {
          core.objQueueFinish(caller, clientId, operation, result)
          void providerJobs()
          return
        }
        core.objIdemLocal(caller, clientId, result === null ? "forgotten" : { result })
        core.objJobDrop("obj_idem_store", caller, clientId)
        void providerJob("obj_idem_store", { caller, key: clientId, result, gen: idemGen(caller, clientId, true) })
      },
    }
  }

  // A held report still in flight must not put its retry back after release.
  function cancelAskErrorRetries(comment: string): void {
    for (const attempt of objAttempts) {
      if (attempt.method === "obj_ask_sent" && attempt.payload.comment === comment && attempt.payload.error) objAttempts.delete(attempt)
    }
  }

  function askAttempt({ comment, to }: Pick<ObjTag, "comment" | "to">) {
    if (!to || (!objProvider && !comment)) return
    const attempt = { method: objProvider ? "obj_ask_sent" : "obj_ask", payload: { comment, to } }
    objAttempts.add(attempt)
    return attempt
  }

  /**
   * sends what an ask or a chat turn returned through the ordinary send path (the policy, every send check and the judge), as the caller's
   * endpoint or the human, and reports it back; a retried `client_id` answers its stored result without sending again
   */
  async function objSend(
    s: Conn<Connection>,
    method: string,
    result: Record<string, unknown>,
    params: Record<string, unknown>,
    caller: string,
    operation?: ProviderSend,
  ): Promise<Record<string, unknown>> {
    if (result.duplicate) {
      const { duplicate: _, send: __, ...cached } = result
      if (!options.objectivesProvider || typeof params.client_id !== "string") return cached
      const kept = core.objIdemLocal(caller, params.client_id)
      const known = kept && kept !== "forgotten" ? (kept.result ?? kept.prior) : undefined
      const final = known && sameOperation(known as Record<string, unknown>, cached) ? (known as Record<string, unknown>) : cached
      if (final === known) objSink().idemStore(caller, params.client_id, final)
      else core.objIdemLocal(caller, params.client_id, { result: final })
      return final
    }
    const sink = objSink(operation)
    const { send: spec, ...out } = result as {
      send?: { to?: string; address: string | null; text: string; thread: string; via?: string; obj?: unknown; comment?: string }
    }
    if (!spec) {
      sink.idemStore(caller, params.client_id, out)
      return out
    }
    const from = s.data.lineage ?? s.data.endpoint ?? core.humanId()
    const origin: JudgeOrigin = {
      ...(s.data.tty === undefined ? {} : { tty: s.data.tty, ...(atTerminal(s) ? {} : { unverified: true }) }),
      objectives: true,
      obj: { via: spec.via ?? null, obj: spec.obj },
    }
    const send = async (body: SendParams) => {
      loadPolicy()
      if (policyError) throw new RelayError("policy_refused", policyError)
      return judge.send(from, body, origin, deliver)
    }
    let final: Record<string, unknown>
    if (method === "obj_chat_send") {
      try {
        if (!spec.address) throw new RelayError("not_found", "the chat's endpoint is gone")
        if (core.route(spec.address) !== null || (spec.to && core.machineOf(spec.to) !== null))
          throw new RelayError("not_found", "a broker-local chat cannot be delivered to another machine")
        const sent = await send({ to: spec.address, body: spec.text, thread: spec.thread })
        const seq = (out as { seq: number }).seq
        if (sent.held) core.objState(`hold:${sent.held.hold_id}`, JSON.stringify({ chat: String(params.chat), seq }))
        else await sink.chatSent(String(params.chat), seq)
        final = { ...out, id: sent.id }
      } catch (error) {
        await sink.chatUnsend(String(params.chat), (out as { seq: number }).seq)
        sink.idemStore(caller, params.client_id, null)
        throw error
      }
    } else {
      const failed = (step: string, id: string, error: unknown) => {
        log(`Objectives ${step} failed for comment ${spec.comment} ${id} (${error instanceof Error ? error.name : "error"})`)
      }
      const saveHold = (hold: string, tag: ObjTag) => {
        try {
          core.objState(`hold:${hold}`, JSON.stringify(tag))
        } catch (error) {
          failed("hold record", `hold:${hold}`, error)
        }
      }
      try {
        if (objProvider && !spec.to) throw new RelayError("unavailable", "the provider omitted the ask target")
        if (!spec.address) throw new RelayError("not_found", "the item's agent is gone")
        const tag = { comment: spec.comment!, to: spec.to!, via: spec.via ?? null, obj: spec.obj ?? null }
        origin.obj = tag
        const attempt = askAttempt(tag)
        let sent: SendResult
        try {
          sent = await send({ to: spec.address, body: spec.text, thread: spec.thread, kind: "request" })
          if (sent.held) {
            if (sent.held.side !== "local") saveHold(sent.held.hold_id, tag)
          } else if (!origin.recordedAsk) await registerAsk(sent.id, () => sink.askSent(spec.comment!, { message: sent.id, to: spec.to }))
        } finally {
          if (attempt) objAttempts.delete(attempt)
        }
        if (sent.held) {
          try {
            await sink.askSent(tag.comment, { error: "held" })
          } catch (error) {
            failed("hold marker", `hold:${sent.held.hold_id}`, error)
          }
          final = { ...out, message: null, pending: false, held: true }
        } else final = { ...out, message: sent.id }
      } catch (error) {
        if (origin.recordedAsk) {
          failed("ask bookkeeping", `message ${origin.recordedAsk}`, error)
          final = { ...out, message: origin.recordedAsk }
        } else {
          const code = error instanceof RelayError ? error.code : "unavailable"
          await sink.askSent(spec.comment!, { error: code })
          final = { ...out, message: null, pending: false, error: code }
        }
      }
    }
    sink.idemStore(caller, params.client_id, !objProvider && method === "obj_ask" && final.error === "unavailable" ? null : final)
    if (objProvider && origin.recordedAsk) await registrationWaiters.get(origin.recordedAsk)?.promise
    return final
  }

  function advanceGrantRevision(item: string): void {
    core.objState(`rev:${item}`, String(Number(core.objState(`rev:${item}`) ?? 0) + 1))
  }

  function grantMapped(endpoint: string, mapped: unknown): Promise<boolean> {
    return checkGrant(endpoint, { mapped, finish: (objective) => !!objective && core.objSetObjective(endpoint, objective) })
  }

  type GrantCheck = { mapped: unknown; finish: (objective: EndpointView["objective"]) => boolean } | { item: string; job: number }

  /** Finish a mapping in the same turn as the revision check. A frame can only remove the mapping it questioned. */
  async function checkGrant(endpoint: string, check: GrantCheck): Promise<boolean> {
    if (closing) return false
    let item: string
    let objective: EndpointView["objective"]
    if ("job" in check) item = check.item
    else {
      const { mapped } = check
      if (!mapped || typeof mapped !== "object" || !("item" in mapped) || typeof mapped.item !== "string") return check.finish(undefined)
      objective = mapped as NonNullable<EndpointView["objective"]>
      item = objective.item
    }
    const caller = core.objProviderCaller({ kind: "endpoint", id: endpoint, auth: "session" })
    const marks = () => core.objState(`rev:${item}`)
    for (let read = 0; read < 5; read++) {
      const before = marks()
      // A late close may predate this grant. Either an open or a new close must invalidate the read.
      if (objective && core.objState(`closed:${item}`) === "1") core.objState(`closed:${item}`, "checking")
      let result: unknown
      try {
        result = await options.objectivesProvider!.call(caller, "obj_get", { item })
      } catch (error) {
        if (error instanceof RelayError && error.code === "rate_limited") throw new RelayError("unavailable", error.message)
        if (error instanceof RelayError && error.code === "unavailable") throw error
        if (objective && !(error instanceof RelayError)) throw error
        result = { agent: null }
      }
      if (closing || ("job" in check && !core.objJobLive(check.job))) return false
      if (marks() !== before) continue
      if (!result || typeof result !== "object" || Array.isArray(result)) throw new RelayError("unavailable", "obj_get did not return an object")
      const now = result as Record<string, unknown>
      const current = now.agent === endpoint && now.state_category !== "completed" && now.state_category !== "canceled" && !now.archived_at
      if ("job" in check) {
        if (!current) core.objClearObjective(item, endpoint)
        return false
      }
      const installed = check.finish(current ? objective : undefined)
      if (installed) advanceGrantRevision(item)
      return installed
    }
    throw new RelayError("unavailable", `${objective?.short_id ?? item} kept changing while its mapping was checked`)
  }

  function objHold(hold: string): ObjTag | { chat: string; seq: number } | null {
    const kept = core.objState(`hold:${hold}`)
    return kept ? JSON.parse(kept) : null
  }

  /** a held ask whose hold was released: its message now takes the answer; a held chat turn now shows */
  async function objHoldReleased(hold: string, released: SendResult, origin?: JudgeOrigin): Promise<void> {
    if (typeof released.id !== "string") return
    const saved = origin?.recordedAsk ? origin.obj : (objHold(hold) ?? origin?.obj)
    if (!saved) return
    if ("chat" in saved) {
      await objSink().chatSent(saved.chat, Number(saved.seq))
      core.objState(`hold:${hold}`, "")
      objFlush()
      return
    }
    const { comment, to } = saved
    if (!comment) return
    if (!origin?.recordedAsk) await registerAsk(released.id, () => objSink().askSent(comment, { message: released.id, ...(to ? { to } : {}) }))
    judge.notifyAfterSend(!!origin?.recordedAsk, () => {
      core.objState(`hold:${hold}`, "")
      objFlush()
    })
    if (objProvider && origin?.recordedAsk) await registrationWaiters.get(origin.recordedAsk)?.promise
  }

  /** a hold refused or expired unreviewed: a chat turn it carried is taken back, and the hold is forgotten */
  async function objHoldRefused(hold: string): Promise<void> {
    const kept = core.objState(`hold:${hold}`)
    if (!kept) return
    const turn = JSON.parse(kept) as { chat?: string; seq?: number }
    if (typeof turn.chat === "string") await objSink().chatUnsend(turn.chat, Number(turn.seq))
    core.objState(`hold:${hold}`, "")
  }

  /** Only the caller's wait expires. The queued registration continues to gate answers. */
  function dispatchAsk(message: string): void {
    if (closing) return
    const { promise, resolve } = Promise.withResolvers<void>()
    const done = () => {
      clearTimeout(timer)
      registrationWaiters.delete(message)
      resolve()
    }
    const timer = setTimeout(done, ASK_REGISTRATION_WAIT_MS)
    registrationWaiters.set(message, { promise, done })
    void providerJobs()
  }

  const asksRegistering = new Map<string, Promise<unknown>>()

  /** registers an ask's message; a reply that arrives meanwhile is reported once the registration is done */
  async function registerAsk(message: string, register: () => Promise<unknown> | undefined): Promise<void> {
    const done = Promise.resolve(register())
    asksRegistering.set(
      message,
      done.catch(() => {}),
    )
    try {
      await done
    } finally {
      asksRegistering.delete(message)
    }
  }

  /** a host call to the external provider that must reach it: tried now, and kept and retried by the sweep when the provider is down */
  async function providerJob(method: string, payload: Record<string, unknown>): Promise<void> {
    const provider = options.objectivesProvider
    if (!provider) return
    const attempt = { method, payload }
    objAttempts.add(attempt)
    try {
      if (method === "obj_grant_map") await principalsFresh()
      const answer = await provider.call(OBJ_SYSTEM, method, payload)
      if (method === "obj_grant_map" && typeof payload.endpoint === "string") await grantMapped(payload.endpoint, answer)
    } catch (error) {
      if (closing || !objAttempts.has(attempt) || (error instanceof RelayError && error.code !== "unavailable") || !idemCurrent(method, payload)) return
      core.objJobAdd(method, payload, options.objectivesRetryMs)
    } finally {
      objAttempts.delete(attempt)
    }
  }

  /** the generation of a caller's client_id at the host: a newer store or send of the key makes older idempotency calls for it moot */
  function idemGen(caller: string, key: string, next = false): string {
    return core.objIdemGen(caller, key, next)
  }

  /** whether an `obj_idem_store` call is still the newest for its key; every other host call is */
  function idemCurrent(method: string, payload: Record<string, unknown>): boolean {
    if (method !== "obj_idem_store" || typeof payload.caller !== "string" || typeof payload.key !== "string") return true
    return payload.gen === idemGen(payload.caller, payload.key)
  }

  /** whether a provider's duplicate answer is the operation the host kept: the same ask comment or chat turn */
  function sameOperation(kept: Record<string, unknown>, cached: Record<string, unknown>): boolean {
    const id = (r: Record<string, unknown>) => (r.ask as { id?: string } | undefined)?.id ?? r.seq
    return id(kept) !== undefined && id(kept) === id(cached)
  }

  type BindingChange = "binding_changed" | "downgraded"

  function bindingChange(target: string, home: string): BindingChange | undefined {
    if (target !== providerTarget) return "binding_changed"
    if (!objServed) return
    const ops = objProvider?.providerOps?.()
    if (!ops) return "downgraded"
    if (home !== ops.home) return "binding_changed"
  }

  function requireBinding(target: string, home: string): void {
    if (!objServed || bindingChange(target, home)) throw new RelayError("unavailable", "the original provider binding is not available")
  }

  function expireProviderForget(id: number, caller: string, key: string, op: string, reason: BindingChange): boolean {
    if (!objServed || !core.objFinishDone(id, caller, key, op, "expired", reason)) return false
    log(`relay broker: pending provider forget expired (${reason})`)
    return true
  }

  function priorProviderSend(caller: string, key: string): ProviderSend | null {
    const prior = core.objProviderSend(caller, key)
    if (!prior) return null
    if (prior.state === "forget") {
      if (prior.expires <= (options.now ?? Date.now)()) {
        if (!prior.job) return core.objProviderSend(caller, key, null)
        const change = bindingChange(prior.target, prior.home)
        if (change && prior.op_id && expireProviderForget(prior.job, caller, key, prior.op_id, change)) return null
      }
      requireBinding(prior.target, prior.home)
    } else if (bindingChange(prior.target, prior.home)) {
      if (prior.job && prior.op_id) core.objFinishDone(prior.job, caller, key, prior.op_id, "stale")
      else core.objProviderSend(caller, key, null)
      return null
    }
    return prior
  }

  async function finishProvider(provider: ObjectivesProvider, id: number, job: Finish): Promise<void> {
    const { target, ...params } = job
    requireBinding(target, params.home)
    const { caller, key, expected_op, result } = params
    try {
      const answer = (await provider.call(OBJ_SYSTEM, "provider_idem_store", params)) as { status?: string } | null
      const status = answer?.status
      if (status !== "stale" && status !== (result === null ? "forgotten" : "stored"))
        throw new RelayError("unavailable", "invalid acknowledgement for provider finish")
      if (!closing) core.objFinishDone(id, caller, key, expected_op, status)
    } catch (error) {
      if (error instanceof RelayError && error.code === "method_not_found") throw new RelayError("unavailable", "provider finish unavailable")
      if (!closing && error instanceof RelayError && error.code !== "unavailable") {
        core.objFinishDone(id, caller, key, expected_op, "refused")
        log(`relay broker: provider refused a send finish (${error.code})`)
      }
      throw error
    }
  }

  async function mapProviderGrant(provider: ObjectivesProvider, id: number, job: ProviderGrant): Promise<boolean> {
    const { target, endpoint, op_id, spend } = job
    if (!core.objProviderGrantLive(job)) return core.objProviderGrantDone(id, job)
    if (target !== providerTarget || !objServed) throw new RelayError("unavailable", "waiting for the original provider")
    if (!job.home) {
      const home = provider.providerOps?.()?.home
      if (!home) {
        db.transaction(() => {
          core.objProviderGrantDone(id, job)
          core.objJobAdd("obj_grant_map", { ...spend, ...job.legacy, endpoint, client_id: `grant:${endpoint}` }, 0)
        })
        return false
      }
      job.home = home
      core.objProviderGrantSave(id, job)
    }
    requireBinding(target, job.home)
    if (!job.mapping) {
      const answer = (await provider.call(OBJ_SYSTEM, "provider_grant_map", { home: job.home, op_id, endpoint, ...spend })) as {
        mapping: ProviderGrant["mapping"] | null
      }
      if (closing) return false
      if (answer?.mapping === undefined) throw new RelayError("unavailable", "invalid grant answer")
      if (!answer.mapping) return core.objProviderGrantDone(id, job)
      job.mapping = answer.mapping
      core.objProviderGrantSave(id, job)
    }
    if (!core.objProviderGrantLive(job)) return core.objProviderGrantDone(id, job)
    return checkGrant(endpoint, { mapped: job.mapping, finish: (objective) => core.objProviderGrantDone(id, job, !!objective) })
  }

  /** retries the provider jobs that are due */
  async function providerJobs(): Promise<void> {
    const provider = options.objectivesProvider
    if (!provider) return
    providerJobsAgain = true
    if (providerJobsRunning) return
    providerJobsRunning = true
    try {
      while (providerJobsAgain) {
        providerJobsAgain = false
        await providerJobsDue(provider)
      }
    } finally {
      providerJobsRunning = false
    }
  }

  async function providerJobsDue(provider: ObjectivesProvider): Promise<void> {
    if (closing) return
    await objStart()
    if (closing) return
    for (const job of core.objJobsDue()) {
      if (closing) return
      const payload = job.payload as Record<string, unknown>
      try {
        const finish = job.kind === "provider_idem_store" ? (job.payload as Finish) : null
        const change = finish && bindingChange(finish.target, finish.home)
        if (finish && change) {
          if (finish.result !== null) core.objFinishDone(job.id, finish.caller, finish.key, finish.expected_op, "stale")
          else if (!expireProviderForget(job.id, finish.caller, finish.key, finish.expected_op, change))
            core.objJobDone(job.id, true, job.attempts, options.objectivesRetryMs)
          continue
        }
        await principalsFresh()
        if (closing || !core.objJobLive(job.id)) continue
        if (finish) {
          await finishProvider(provider, job.id, finish)
          continue
        }
        if (job.kind === "provider_grant_map") {
          await mapProviderGrant(provider, job.id, job.payload as ProviderGrant)
          providerJobsAgain = true
          continue
        }
        if (job.kind === "obj_answered") {
          const message = String((job.payload as { message?: unknown }).message)
          if (asksRegistering.has(message) || core.objAskRegistering(message)) continue
        }
        if (job.kind === "grant_recheck") {
          if (typeof payload.endpoint === "string" && typeof payload.item === "string") await checkGrant(payload.endpoint, { item: payload.item, job: job.id })
        } else if (idemCurrent(job.kind, payload)) {
          const answer = await provider.call(OBJ_SYSTEM, job.kind, payload)
          if (job.kind === "obj_grant_map" && typeof payload.endpoint === "string") await grantMapped(payload.endpoint, answer)
        }
        if (!closing) core.objJobDone(job.id, false, job.attempts)
      } catch (error) {
        if (closing) return
        const retry = !(error instanceof RelayError) || error.code === "unavailable" || (job.kind === "provider_grant_map" && error.code === "method_not_found")
        if (job.kind === "provider_grant_map" && (!retry || !core.objProviderGrantLive(job.payload as ProviderGrant))) {
          core.objProviderGrantDone(job.id, job.payload as ProviderGrant)
          providerJobsAgain = true
        } else core.objJobDone(job.id, retry, job.attempts, options.objectivesRetryMs)
      } finally {
        if (job.kind === "obj_ask_sent" && typeof payload?.message === "string") registrationWaiters.get(payload.message)?.done()
      }
    }
  }

  function launcherReservation(method: string, params: Record<string, unknown>) {
    if ((method === "obj_chat_state" || method === "obj_chat_reply") && typeof params.chat === "string")
      return launches.find(params.chat, bridge?.chatSync?.()) ?? launches.find(params.chat)
  }

  async function launcherCall(s: Conn<Connection>, method: string, params: Record<string, unknown>, row: Reservation) {
    const link = bridge?.chatSync?.() ?? null
    launches.require(row, link)
    const id = s.data.endpoint
    const binding = method === "obj_chat_state" && params.state === "ready"
    const verify = () => {
      launches.require(row, link)
      if (!id || s.data.closed || s.data.lineage || !matchesChat(row, id) || (row.endpoint_id && row.endpoint_id !== id)) throw missingChat()
    }
    verify()
    if (method === "obj_chat_reply" && !row.endpoint_id) throw missingChat()
    if (binding || method === "obj_chat_reply") {
      const [state] = await launches.check(link, [row])
      launches.require(row, link)
      if (state !== "ready" && (!binding || row.endpoint_id)) throw unconfirmed()
    }
    const result = await forwardObj(s, method, params, { link, verify })
    launches.require(row, link)
    if (method === "obj_chat_state") {
      const state = (result as { state?: unknown } | null)?.state
      if (state === "ended" || state === "failed") launches.stop(row)
      else if (binding && state === "ready" && id && !s.data.closed && matchesChat(row, id)) launches.bind(row, id)
      else throw unconfirmed()
    }
    return result
  }

  async function keyedProviderSend(
    s: Conn<Connection>,
    provider: ObjectivesProvider,
    actor: ReturnType<FederatedCore["objProviderCaller"]>,
    method: string,
    params: Record<string, unknown>,
    key: string,
    home: string,
  ): Promise<Record<string, unknown>> {
    const caller = actor.principal
    const busy = `${caller}\0${key}`
    if (objSending.has(busy)) throw new RelayError("unavailable", `the first call with client_id ${key} is still running`, 1)
    objSending.add(busy)
    try {
      const prior = priorProviderSend(caller, key)
      if (prior?.state === "forget") {
        if (!prior.job || !prior.op_id) throw new RelayError("unavailable", "the provider refused to forget this turn")
        await finishProvider(provider, prior.job, { target: prior.target, home, caller, key, expected_op: prior.op_id, result: null })
      } else if (!prior && core.objIdemLocal(caller, key) === "forgotten") {
        await provider.call(OBJ_SYSTEM, "obj_idem_store", { caller, key, result: null })
        core.objJobDrop("obj_idem_store", caller, key)
        idemGen(caller, key, true)
        core.objIdemLocal(caller, key, null)
      }
      // Reusing an expired key can create a new operation even if its answer is lost.
      const now = (options.now ?? Date.now)()
      const planning = !prior || prior.state === "forget" || prior.expires <= now
      if (planning) {
        const plan: ProviderSend = {
          target: providerTarget,
          home,
          state: "planning",
          expires: now + LIMITS.idempotencyS * 1000,
        }
        if (prior?.op_id && prior.state !== "forget") {
          plan.op_id = prior.op_id
          if (prior.result) plan.result = prior.result
        }
        core.objProviderSend(caller, key, plan)
      }
      const answer = (await provider.call(actor, "provider_send", { home, method, params })) as {
        op_id: string | null
        state: "planned" | "stored" | "legacy"
        expires_at: string
        result: Record<string, unknown>
      }
      if (answer.state === "legacy" && answer.op_id === null && answer.result.duplicate === true) {
        core.objProviderSend(caller, key, null)
        idemGen(caller, key, true)
        return objSend(s, method, answer.result, params, caller)
      }
      if (!answer.op_id || answer.state === "legacy") throw new RelayError("unavailable", "missing provider operation")
      const op: ProviderSend = { target: providerTarget, home, op_id: answer.op_id, state: answer.state, expires: Date.parse(answer.expires_at) }
      if (answer.result.duplicate) {
        const { send: _, duplicate: __, ...cached } = answer.result
        if (prior?.op_id === op.op_id && prior?.result) {
          if (planning || prior.state === "planning") core.objProviderSend(caller, key, { ...op, result: prior.result })
          for (const field of ["message", "pending", "held", "error", "id"]) if (field in prior.result) cached[field] = prior.result[field]
        } else core.objProviderSend(caller, key, op)
        return cached
      }
      core.objProviderSend(caller, key, op)
      return await objSend(s, method, answer.result, params, caller, op)
    } finally {
      objSending.delete(busy)
    }
  }

  async function objectives(s: Conn<Connection>, method: string, params: Record<string, unknown>): Promise<unknown> {
    if (method === "obj_watch" && options.objectivesProvider) {
      if (params.off === true) {
        s.data.objWatch = undefined
        return { watching: [] }
      }
      const provider = options.objectivesProvider
      const caller = await pollCaller(objActor(s))
      type Listed = { spaces?: { address: string }[] }
      let watch: Set<string> | "all" = "all"
      if (params.spaces !== undefined) {
        if (!Array.isArray(params.spaces)) throw new RelayError("invalid_params", "spaces is a list of spaces")
        watch = new Set()
        for (const space of params.spaces) {
          const named = ((await provider.call(caller, "obj_spaces", { space })) as Listed).spaces?.[0]?.address
          if (named !== undefined) watch.add(named)
        }
      }
      const all = ((await provider.call(caller, "obj_spaces", {})) as Listed).spaces ?? []
      s.data.objWatch = watch
      return { watching: all.map((sp) => sp.address).filter((address) => watch === "all" || watch.has(address)) }
    }
    if (method === "obj_watch") {
      if (params.off === true) {
        s.data.objWatch = undefined
        return { watching: [] }
      }
      if (params.spaces === undefined) s.data.objWatch = "all"
      else {
        if (!Array.isArray(params.spaces)) throw new RelayError("invalid_params", "spaces is a list of spaces")
        const ids = params.spaces.map((space) => (core.objCall(objActor(s), "obj_spaces", { space }) as { spaces: { id: string }[] }).spaces[0]!.id)
        s.data.objWatch = new Set(ids)
      }
      const visible = core.objectives.visibleSpaces(core.objCaller(objActor(s)))
      return {
        watching: visible
          .filter(({ space }) => s.data.objWatch === "all" || (s.data.objWatch as Set<string>).has(space.id))
          .map(({ space }) => core.objectives.spaceAddress(space)),
      }
    }
    if (method === "obj_forward") throw new RelayError("unauthorized", "obj_forward is a bridge method")
    if (method === "obj_chat_sync") throw new RelayError("method_not_found", "obj_chat_sync is a bridge method")
    const actor = objActor(s)
    if (objReadOnly(actor) && OBJ_MUTATING.has(method)) throw new RelayError("unauthorized", "this session only reads objectives")
    if (objCallHome(method, params) === "org") {
      const row = launcherReservation(method, params)
      if (row) return await launcherCall(s, method, params, row)
      return forwardObj(s, method, params)
    }
    const { wait_s: _, ...local } = stripObjRouting(method, params)
    const provider = options.objectivesProvider
    if (provider) {
      await principalsFresh()
      const key = (method === "obj_ask" || method === "obj_chat_send") && typeof params.client_id === "string" ? params.client_id : null
      if (key !== null && !objServed) {
        await objStart()
        if (!objServed) throw new RelayError("unavailable", "provider capabilities unavailable")
      }
      const pcaller = core.objProviderCaller(key === null ? actor : objLiveActor(s))
      const home = provider.providerOps?.()?.home
      let out: Record<string, unknown>
      if (key !== null && home) out = await keyedProviderSend(s, provider, pcaller, method, local, key, home)
      else {
        if (key !== null) {
          priorProviderSend(pcaller.principal, key)
          const kept = core.objIdemLocal(pcaller.principal, key)
          if (kept && kept !== "forgotten" && kept.result === null && kept.boot === BOOT)
            throw new RelayError("unavailable", `the first call with client_id ${key} is still running`, 1)
          const prior = kept && kept !== "forgotten" && kept.result !== null ? kept.result : undefined
          core.objIdemLocal(pcaller.principal, key, { result: null, boot: BOOT, ...(prior !== undefined ? { prior } : {}) })
          if (kept === "forgotten") {
            try {
              await provider.call(OBJ_SYSTEM, "obj_idem_store", { caller: pcaller.principal, key, result: null })
            } catch (error) {
              core.objIdemLocal(pcaller.principal, key, "forgotten")
              throw error
            }
            core.objJobDrop("obj_idem_store", pcaller.principal, key)
            idemGen(pcaller.principal, key, true)
          }
        }
        try {
          out = (await provider.call(pcaller, method, local)) as Record<string, unknown>
        } catch (error) {
          const pending = key === null ? null : core.objIdemLocal(pcaller.principal, key)
          if (key !== null && pending && pending !== "forgotten" && pending.result === null)
            core.objIdemLocal(pcaller.principal, key, pending.prior !== undefined ? { result: pending.prior } : null)
          throw error
        }
        if (key !== null) idemGen(pcaller.principal, key, true)
        if ((method === "obj_ask" || method === "obj_chat_send") && out && typeof out === "object")
          out = await objSend(s, method, out, params, pcaller.principal)
      }
      judge.notifyAfterSend(method === "obj_ask" && typeof out.message === "string", objFlush)
      const waitS = Math.min(Number(params.wait_s ?? 0) || 0, LIMITS.waitMaxS)
      if (waitS > 0 && method === "obj_ask" && out.pending && typeof out.message === "string") {
        const ask = out.ask as { id: string; item: string }
        const reading = { cursor: null as string | null }
        return (
          (await objWaitAsync(s, waitS, async (until) => {
            const answer = await providerAnswer(s, ask.item, ask.id, reading, until)
            return answer ? { ...out, answer, pending: false } : null
          })) ?? out
        )
      }
      if (waitS > 0 && method === "obj_chat_messages" && !(out as { messages?: unknown[] }).messages?.length)
        return (
          (await objWaitAsync(s, waitS, async (until) => {
            const caller = await pollCaller(objLiveActor(s))
            if (Date.now() >= until || inputEnded(s)) return null
            const again = (await provider.call(caller, method, local)) as { messages: unknown[]; state: string }
            if (!again) return null
            return again.messages.length || again.state === "ended" || again.state === "failed" ? again : null
          })) ?? out
        )
      return out
    }
    const caller = core.objCaller(actor)
    const sending =
      (method === "obj_ask" || method === "obj_chat_send") && typeof params.client_id === "string" ? `${caller.principal}\0${params.client_id}` : null
    if (sending !== null && objSending.has(sending))
      throw new RelayError("unavailable", `the first call with client_id ${params.client_id as string} is still running`, 1)
    let result = core.objCall(actor, method, local) as Record<string, unknown>
    if (method === "obj_ask" || method === "obj_chat_send") {
      const turns = method === "obj_chat_send" ? core.objHoldTurns(String(params.chat), result.seq) : []
      if (sending !== null) objSending.add(sending)
      try {
        result = await objSend(s, method, result, params, caller.principal)
      } finally {
        if (sending !== null) objSending.delete(sending)
      }
      core.objReleaseTurns(turns)
    }
    judge.notifyAfterSend(method === "obj_ask" && typeof result.message === "string", objFlush)
    const wait = Math.min(Number(params.wait_s ?? 0) || 0, LIMITS.waitMaxS)
    if (wait > 0 && method === "obj_ask" && result.pending)
      return objWait(s, wait, () => {
        const answer = core.objectives.askAnswer(core.objCaller(objLiveActor(s)), (result.ask as { id: string }).id)
        return answer ? { ...result, answer, pending: false } : null
      }).then((r) => r ?? result)
    if (wait > 0 && method === "obj_chat_messages" && !(result as { messages: unknown[] }).messages.length)
      return objWait(s, wait, () => {
        const again = core.objCall(objLiveActor(s), method, local) as { messages: unknown[]; state: string }
        return again.messages.length || again.state === "ended" || again.state === "failed" ? again : null
      }).then((r) => r ?? result)
    return result
  }

  /** the provider caller for a poll that may disclose a result: the principals synced and the caller derived again */
  async function pollCaller(actor: ScopeActor | null): Promise<ReturnType<typeof core.objProviderCaller>> {
    await principalsFresh()
    return core.objProviderCaller(actor)
  }

  /** an ask's answer comment at an external provider: a bounded number of pages per poll, from where the last one stopped */
  async function providerAnswer(s: Conn<Connection>, item: string, ask: string, reading: { cursor: string | null }, until: number): Promise<unknown> {
    const provider = options.objectivesProvider!
    const limit = Math.min(200, provider.limits().objPageMax ?? 200)
    for (let page = 0; page < 5; page++) {
      if (Date.now() >= until || inputEnded(s)) return null
      const caller = await pollCaller(objLiveActor(s))
      if (Date.now() >= until || inputEnded(s)) return null
      const got = (await provider.call(caller, "obj_records", { type: "comment", item, limit, ...(reading.cursor ? { cursor: reading.cursor } : {}) })) as {
        records: { kind?: string; reply_to?: string | null }[]
        cursor: string | null
      }
      if (!got) return null
      const answer = got.records.find((r) => r.kind === "answer" && r.reply_to === ask)
      if (answer) return answer
      if (!got.cursor) return null
      reading.cursor = got.cursor
    }
    return null
  }

  /** {@link objWait} for a check that calls the provider, once a second */
  async function objWaitAsync<T>(s: Conn<Connection>, waitS: number, check: (until: number) => Promise<T | null>): Promise<T | null> {
    const until = Date.now() + waitS * 1000
    while (Date.now() < until && !inputEnded(s) && !closing) {
      await waiter(s, Math.min(1000, until - Date.now())).promise
      if (Date.now() >= until || inputEnded(s) || closing) break
      const timeout = waiter(s, until - Date.now())
      const done = await Promise.race([check(until), timeout.promise]).finally(timeout.done)
      if (done) return done
    }
    return null
  }

  /** polls `check` until it answers or `waitS` passes; the connection closing ends the wait */
  async function objWait<T>(s: Conn<Connection>, waitS: number, check: () => T | null): Promise<T | null> {
    const until = Date.now() + waitS * 1000
    while (Date.now() < until && !inputEnded(s) && !closing) {
      await waiter(s, Math.min(250, until - Date.now())).promise
      if (Date.now() >= until || inputEnded(s) || closing) break
      const done = check()
      if (done) return done
    }
    return null
  }

  /** the actor a held wait polls as: the connection's, derived again, and refused once its endpoint is gone or retired */
  function objLiveActor(s: Conn<Connection>): ScopeActor | null {
    const actor = objActor(s)
    if (actor?.kind === "endpoint" && !core.objEndpointLive(actor.id)) throw new RelayError("unauthorized", "this connection has no endpoint")
    return actor
  }

  /** a plain observer reads objectives and writes nothing, unless it is the human at a terminal */
  function objActor(s: Conn<Connection>): ScopeActor | null {
    if (s.data.observer && !s.data.lineage && !atTerminal(s)) return null
    return actorOf(s)
  }

  /** where a reference points: the org's hub, this machine, or neither (a `$<i>` batch reference or no reference) */
  function objRefHome(value: unknown): "org" | "local" | null {
    if (typeof value !== "string" || !value.trim() || value.startsWith("$")) return null
    const text = value.trim()
    const slash = text.indexOf("/")
    if (slash > 0) return ["local", "me", core.user].includes(text.slice(0, slash)) ? "local" : "org"
    if (text.startsWith("chat_") && launches.find(text)) return "org"
    if (options.objectivesProvider && core.objState(`hubchat:${text}`) === "1") return "org"
    if (options.objectivesProvider || core.objectives.hasRef(text)) return "local"
    return /^(obj|spc|chat|cmt|rel|lnk|lbl|cyc|ms|viw|tpl|upd|st)_/.test(text) || OBJ_SHORT_ID.test(text) ? "org" : "local"
  }

  type ObjHome = "local" | "org"

  function objHome(value: unknown): ObjHome | undefined {
    if (value !== undefined && value !== "local" && value !== "org") throw new RelayError("invalid_params", "home is local or org")
    return value
  }

  function reviewHome(item: unknown, home?: ObjHome, inherited?: ObjHome): ObjHome | null {
    const text = typeof item === "string" ? item.trim() : ""
    const slash = text.indexOf("/")
    if (slash > 0) {
      const prefix = text.slice(0, slash)
      const account = bridge?.objectiveRoute?.()?.account
      if (prefix === core.user && prefix === (account ?? bridge?.status().account)) {
        if (home) return home
        throw new RelayError("invalid_params", "the account is also a local alias, qualify the item with local/ or pass home")
      }
      if (objLocalRef(text)) {
        if (home === "org") throw new RelayError("invalid_params", "a local item cannot have an org home")
        return "local"
      }
      if (account && prefix !== account) throw new RelayError("not_found", "unknown objectives home")
      return "org"
    }
    const selected = home ?? inherited
    if (selected) return selected
    const resolved = objRefHome(text)
    // The hub does not publish an inventory of its independently allocated short ids.
    if (resolved === "local" && bridge && !objProvider && OBJ_SHORT_ID.test(text)) {
      const route = bridge.objectiveRoute?.()
      if (route && !servesReviews(route)) return resolved
      const account = route?.account ?? bridge.status().account
      throw new RelayError("invalid_params", `ambiguous item in local and org${account ? ` (${account})` : ""}, qualify the item or pass home`)
    }
    return resolved
  }

  function objCallHome(method: string, params: Record<string, unknown>, inherited?: ObjHome): ObjHome | null {
    const home = objHome(params.home)
    if (method === "obj_batch") return objBatchHome(params.ops, home)
    if (reviewMethod(method)) return reviewHome(params.item, home, inherited)
    if (method === "obj_space_create") return params.org === true || (home ?? inherited) === "org" ? "org" : "local"
    const row = launcherReservation(method, params)
    if (row) launches.require(row, bridge?.chatSync?.() ?? null)
    const refs = objRefs(method, params)
    const homes = refs.map(objRefHome)
    if (homes.includes("org")) return "org"
    if (home) return home
    if (inherited && !refs.some(objLocalRef)) return inherited
    return homes.includes("local") ? "local" : null
  }

  function objBatchHome(ops: unknown, home?: ObjHome): ObjHome | null {
    if (!Array.isArray(ops)) return home ?? null
    const homes: (ObjHome | null)[] = []
    for (const op of ops) {
      const method = op?.method
      const params = op?.params ?? {}
      try {
        if (method === "obj_chat_sync") throw new RelayError("method_not_found", "obj_chat_sync is a bridge method")
        if (launcherReservation(method, params)) throw new RelayError("invalid_params", "a chat launcher must call the broker outside a batch")
        const refs = objBatchRefs(reviewMethod(method) ? params.item : params)
        const inherited = refs.map((i) => homes[i]).find((h) => h != null) ?? home
        homes.push(method === "obj_batch" ? null : objCallHome(method, params, inherited))
      } catch (error) {
        if (error instanceof RelayError) throw new RelayError(error.code, `op ${homes.length}: ${error.message}`, error.retryAfterS, { op: homes.length })
        throw error
      }
    }
    if (homes.includes("org") && homes.includes("local"))
      throw new RelayError("invalid_params", "a batch is on this machine's spaces or on the org's, not both")
    return homes.includes("org") ? "org" : homes.includes("local") ? "local" : (home ?? null)
  }

  /** the references that decide an `obj_*` call's home, a relation's ends among them */
  function objRefs(method: string, params: Record<string, unknown>): unknown[] {
    const keys = [
      "space",
      "item",
      "parent",
      "project",
      "chat",
      ...(method === "obj_release" ? ["agent"] : []),
      ...(method === "obj_put" || method === "obj_rm" ? ["id"] : []),
      ...(method === "obj_put" && params.type === "relation" ? ["from", "to"] : []),
    ]
    return [...keys.map((key) => params[key]), ...(Array.isArray(params.spaces) ? params.spaces : [])]
  }

  /** a reference that names this machine by its home segment */
  function objLocalRef(value: unknown): boolean {
    if (typeof value !== "string") return false
    const text = value.trim()
    const slash = text.indexOf("/")
    return slash > 0 && ["local", "me", core.user].includes(text.slice(0, slash))
  }

  /** the ops a batch op's `$<i>` references name */
  function objBatchRefs(value: unknown): number[] {
    if (typeof value === "string") {
      const m = /^\$(\d+)(?:\.[a-z_]+)?$/.exec(value)
      return m ? [Number(m[1])] : []
    }
    if (Array.isArray(value)) return value.flatMap(objBatchRefs)
    if (value && typeof value === "object") return Object.values(value).flatMap(objBatchRefs)
    return []
  }

  function stripObjRouting(method: string, params: Record<string, unknown>): Record<string, unknown> {
    const { home: _, ...sent } = params
    if (method === "obj_space_create") delete sent.org
    if (method === "obj_batch" && Array.isArray(sent.ops)) {
      sent.ops = sent.ops.map((op) =>
        op?.params && typeof op.params === "object" && !Array.isArray(op.params) && op.method !== "obj_batch"
          ? { ...op, params: stripObjRouting(op.method, op.params) }
          : op,
      )
    }
    return sent
  }

  function objReadOnly(actor: ScopeActor | null): boolean {
    return actor === null || (actor.kind === "endpoint" && actor.auth === "lineage")
  }

  function forwardObj(s: Conn<Connection>, method: string, params: Record<string, unknown>, destination?: "topic" | LauncherOrigin): Promise<unknown> {
    const actor = objLiveActor(s)
    const narrow = objReadOnly(actor)
    if (narrow && OBJ_MUTATING.has(method)) throw new RelayError("unauthorized", "this session only reads objectives")
    if (!bridge) throw new RelayError("not_found", `the org's objectives are on its hub, and this broker is not linked to one (${CLI_NAME} cloud enable)`)
    const link = bridge
    const route = link.objectiveRoute?.()
    const checkParts = () => {
      const legacy = !link.objectiveRoute && link.objectives?.()
      requireOrgPart(legacy ? { account: "", has: (part) => part === "objectives" } : route, method, params)
    }
    checkParts()
    if (!link.objForward) throw new RelayError("unavailable", "the hub does not serve objectives")
    const { endpoint, lineage, own, ticket, terminal } = s.data
    const tty = atTerminal(s)
    const from = actor?.kind === "endpoint" ? actor.id : core.humanId()
    function verifyObjOrigin() {
      if (
        closing ||
        inputEnded(s) ||
        s.data.endpoint !== endpoint ||
        s.data.lineage !== lineage ||
        s.data.own !== own ||
        s.data.terminal !== terminal ||
        s.data.ticket !== ticket ||
        (ticket !== undefined && core.wakeTicketHolder(ticket) !== endpoint) ||
        atTerminal(s) !== tty
      )
        throw new RelayError("unauthorized", "the objectives session ended")
      const current = objLiveActor(s)
      if (
        current?.kind !== actor?.kind ||
        objReadOnly(current) !== narrow ||
        (current?.kind === "endpoint" && (current.id !== from || actor?.kind !== "endpoint" || current.auth !== actor.auth))
      )
        throw new RelayError("unauthorized", "the objectives caller changed")
      if (link.objectiveRoute?.() !== route) throw new RelayError("unavailable", "the objectives link changed")
      if (!destination) {
        let home: ObjHome | null
        try {
          home = objCallHome(method, params)
        } catch {
          home = null
        }
        if (home !== "org") throw new RelayError("unavailable", "the objectives home changed")
      }
      checkParts()
    }
    return link.objForward(from, method, stripObjRouting(method, params), {
      verify: verifyObjOrigin,
      ...(destination && destination !== "topic" ? { launcher: destination } : {}),
      ...(s.data.tty === undefined ? {} : { tty }),
      ...(narrow ? { narrow } : {}),
    })
  }

  function helloCapabilities(): string[] {
    const org = "objectives.reviews.org"
    const local = objServed ? ["objectives", ...(objProvider?.capabilities() ?? core.objParts())].filter((part) => part !== org) : []
    if (objServed && bridge?.objForward && servesReviews(bridge.objectiveRoute?.())) local.push(org)
    return [...BROKER_CAPABILITIES, ...(options.hook ? ["hook"] : []), ...local, AGENT_SEARCH]
  }

  /** a watcher whose endpoint disappeared no longer receives frames */
  function objWatchCaller(c: Conn<Connection>) {
    try {
      return core.objCaller(objActor(c))
    } catch (error) {
      if (error instanceof RelayError && error.code === "unauthorized") return null
      throw error
    }
  }

  /** an external provider's events go to the watchers it names, and its messages through the broker's own checks */
  function onProviderFrame(frame: ObjProviderFrame): void {
    if (frame.type === "message") {
      if (core.objProviderMessage(frame)) objFlush()
      return
    }
    if (frame.type === "purge") {
      core.objPurgeThread(frame.thread)
      return
    }
    if (frame.type === "chat_message") {
      for (const c of connections) {
        if (!c.data.objWatch || c.data.closed) continue
        const caller = objWatchCaller(c)
        if (!caller || !frame.readers.includes(caller.principal)) continue
        write(c, { jsonrpc: "2.0", method: "obj_chat", params: { chat: frame.chat, message: frame.message } })
      }
      return
    }
    if (frame.type === "chat_start") {
      const source = typeof frame.source === "string" ? core.objLocalSource(frame.source) : null
      if (!source || typeof frame.token !== "string") {
        void providerJob("obj_chat_failed", { chat: frame.chat, reason: "the agent is not on this machine" })
        return
      }
      objChatStart(
        {
          chat: frame.chat,
          source: source.id,
          endpoint: String(frame.endpoint ?? ""),
          mode: String(frame.mode ?? "seeded"),
          seed: String(frame.seed ?? ""),
          item: String(frame.item ?? ""),
          at_seq: typeof frame.at_seq === "number" ? frame.at_seq : 0,
          token: frame.token,
          harness: source.harness,
          session: source.session,
          transcript: source.transcript,
          cwd: source.cwd,
        },
        { provider: frame.source },
        (reason, clean) => void providerJob("obj_chat_failed", { chat: frame.chat, reason, clean }),
      )
      return
    }
    if (frame.type === "chat_end") {
      objChatStop(frame.chat)
      return
    }
    if (frame.type !== "event" || !Array.isArray(frame.readers)) return
    const changes = frame.event?.changes as Record<string, { from: unknown; to: unknown }> | null
    const from = changes?.agent?.from
    const item = frame.event?.item
    let moved = !!(item && changes?.agent)
    const category = frame.item?.state_category
    const closed = category === "completed" || category === "canceled" || !!frame.item?.archived_at
    if (item && (category || closed)) {
      const state = closed ? "1" : ""
      if ((core.objState(`closed:${item}`) ?? "") !== state) {
        core.objState(`closed:${item}`, state)
        moved = true
      }
    }
    if (item && moved) advanceGrantRevision(item)
    if (item && (closed || typeof from === "string")) {
      const mapped = db
        .all<{ id: string }>(
          `SELECT id FROM endpoints WHERE objective IS NOT NULL AND obj_spend IS NULL
           AND json_extract(CASE WHEN json_valid(objective) THEN objective END, '$.item') = ?`,
          item,
        )
        .filter(({ id }) => closed || id === from)
      for (const { id } of mapped) {
        db.all(
          `DELETE FROM obj_host_jobs WHERE kind = 'grant_recheck'
           AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.item') = ?
           AND json_extract(CASE WHEN json_valid(payload) THEN payload END, '$.endpoint') = ?`,
          item,
          id,
        )
        core.objJobAdd("grant_recheck", { item, endpoint: id }, 0)
      }
      if (mapped.length) void providerJobs()
    }
    for (const c of connections) {
      if (!c.data.objWatch || c.data.closed) continue
      if (c.data.objWatch !== "all" && !c.data.objWatch.has(frame.space)) continue
      const caller = objWatchCaller(c)
      if (!caller || (!frame.readers.includes(caller.principal) && !(caller.steward && !objEventHides(frame.event)))) continue
      write(c, {
        jsonrpc: "2.0",
        method: "obj",
        params: { space: frame.space, seq: frame.seq, event: frame.event, ...(frame.item ? { item: frame.item } : {}) },
      })
    }
  }

  function hubChat(params: Record<string, unknown>, check?: () => ReturnType<FederatedCore["objLocalSource"]>) {
    const { chat, token, endpoint: address } = params
    if (closing || typeof chat !== "string" || !chat || typeof token !== "string" || objChats.has(chat)) return
    const link = bridge?.chatSync?.()
    if (launches.find(chat, link)) return
    const endpoint = String(params.chat_endpoint ?? "")
    const report = (reason: string, clean = false) => {
      const current = bridge?.chatSync?.()
      if (link && (!current || !ownsChat(current, link))) return
      const state = { chat, state: "failed", reason, token, ...(clean ? { clean } : {}) }
      void bridge?.objForward?.(core.humanId(), "obj_chat_state", state, link && current ? { launcher: { link: current } } : {}).catch(() => {})
    }
    const source = check ? check() : typeof address === "string" ? core.objLocalSource(address) : null
    if (check && !source) return
    if (link && (typeof params.chat_endpoint !== "string" || typeof address !== "string")) return report("the launcher could not be reserved")
    if (!link && options.objectivesProvider) core.objState(`hubchat:${chat}`, "1")
    if (!source) return report("the agent is not on this machine")
    const start = (local: NonNullable<typeof source>, row?: Reservation) => {
      objChatStart(
        {
          chat,
          source: local.id,
          endpoint,
          mode: String(params.mode ?? "seeded"),
          seed: String(params.seed ?? ""),
          item: String(params.item ?? ""),
          at_seq: typeof params.at_seq === "number" ? params.at_seq : 0,
          token,
          harness: local.harness,
          session: local.session,
          transcript: local.transcript,
          cwd: local.cwd,
        },
        { hub: address },
        report,
        row,
        check,
      )
    }
    if (!link) return start(source)
    let row: Reservation | undefined
    try {
      row = launches.reserve(link, chat, endpoint, source.id)
    } catch {
      return report("the launcher could not be reserved")
    }
    if (!row) return
    onExpiry.set(row, () => report("chat confirmation timed out"))
    awaitingStart.set(row, () => {
      if (check) {
        if (launches.active(row)) start(source, row)
        return
      }
      const local = typeof address === "string" ? core.objLocalSource(address) : null
      if (!local || local.id !== row.source || local.retired || address !== `${row.account}/${row.machine}/${core.objPrincipal(local.id)?.name}`) {
        launches.stop(row)
        return report("the agent is not on this machine")
      }
      if (launches.active(row)) start(local, row)
    })
    void launches.check(link, [row]).catch(() => {})
  }

  function matchesChat(row: Reservation, id: string) {
    if (core.objChatEndpoint(row.endpoint) !== id || core.machineOf(id) !== null) return false
    const view = core.whoami(id)
    return view.harness === "obj-chat" && view.labels.obj_chat === row.chat
  }

  function stopReserved(row: Reservation, expired: boolean) {
    awaitingStart.delete(row)
    if (expired) onExpiry.get(row)?.()
    onExpiry.delete(row)
    const child = objChats.get(row)
    if (child) {
      child.kill()
      const cancel = chatClock.after(LAUNCHER_KILL_GRACE_MS, () => {
        if (objChats.get(row) === child) child.kill("SIGKILL")
      })
      child.once("exit", cancel)
    }
    const id = row.endpoint_id
    if (id && matchesChat(row, id)) for (const c of connections) if (c.data.endpoint === id) c.end()
  }

  /** stops a chat's launcher: the process this broker started, and any connection of the chat endpoint, so a launcher from before a restart exits too */
  function objChatStop(chat: string, endpoint?: string): void {
    if (launches.find(chat)) return
    objChats.get(chat)?.kill()
    const id = core.objChatEndpoint(endpoint ?? `chat-${chat.slice(-6)}`)
    if (!id) return
    const view = core.whoami(id)
    if (view.harness === "obj-chat" && view.labels.obj_chat === chat) for (const c of connections) if (c.data.endpoint === id) c.end()
  }

  type Launch = Parameters<ObjHost["startChat"]>[0]
  type ChatOrigin = "local" | { hub: unknown } | { provider: unknown }

  function chatDigest(chat: Launch, origin: ChatOrigin) {
    if (chat.mode !== "seeded" || (origin !== "local" && !remotePeek)) return
    try {
      const anchor = peekAnchor(chat.seed, chat.item, chat.at_seq)
      const principal = anchor?.principal
      if (!anchor || principal?.kind !== "agent") return
      const local = core.objPrincipal(chat.source)
      if (!local?.address || local.kind !== "agent") return
      if (origin !== "local" && "hub" in origin) {
        const link = bridge?.status()
        if (!link?.connected || !link.account || origin.hub !== `${link.account}/${link.machine}/${local.name}` || principal.address !== origin.hub) return
        const { kind, harness, labels } = core.whoami(chat.source)
        if (options.bridge?.mirror && !options.bridge.mirror.some((sel) => matches(sel, { kind, harness, labels, handle: local.name }))) return
      } else {
        if (principal.id !== chat.source) return
        if (origin !== "local" && origin.provider !== chat.source && origin.provider !== local.address && origin.provider !== local.name) return
      }
      loadPolicy()
      if (!policyError) return core.peekForChat(chat.source, chat.at_seq, anchor.at)
    } catch {
      // A refused or failed read never prevents a launch.
    }
  }

  /** starts a side chat's launcher detached, its request on stdin; a broker without one marks the chat failed */
  function objChatStart(
    chat: Launch,
    origin: ChatOrigin,
    report: (reason: string, clean: boolean) => void = (reason, clean) => core.objectives.chatFailed(chat.chat, reason, clean),
    row?: Reservation,
    check?: () => ReturnType<FederatedCore["objLocalSource"]>,
  ): void {
    const key = row ?? chat.chat
    if (objChats.has(key) || (!row && launches.find(chat.chat))) return
    const exit = (reason: string, clean = false) => {
      if (closing || (row && !launches.active(row))) return
      if (row) launches.stop(row)
      report(reason, clean)
    }
    const command = chatCommand
    if (!command?.length) {
      exit("unsupported")
      return
    }
    try {
      const peek_digest = chatDigest(chat, origin)
      const { SCP_OBJ_CHAT_REMOTE_PEEK: _consent, ...env } = process.env
      if (check && !check()) {
        if (row) launches.stop(row)
        return
      }
      const child = spawnChild(command[0]!, command.slice(1), { detached: true, stdio: ["pipe", "ignore", "ignore"], env: { ...env, SCP_DIR: dir } })
      objChats.set(key, child)
      if (row) launches.spawned(row)
      const done = (reason: string, clean = false) => {
        if (objChats.get(key) !== child) return
        objChats.delete(key)
        exit(reason, clean)
      }
      child.once("error", () => done("the launcher could not start"))
      child.once("exit", (code) => done(code ? `the launcher exited ${code}` : "the launcher exited", row ? code === 0 : !code))
      child.unref()
      child.stdin?.on("error", () => {})
      const { source_rev: _rev, source_link: _link, ...input } = chat
      child.stdin?.end(`${JSON.stringify({ scp: 1, event: "chat", ...input, peek_digest, ...(row ? { chat_sync: true } : {}) })}\n`)
    } catch {
      exit("the launcher could not start")
    }
  }

  /** wakes the agents objectives messaged and sends each watcher the events of the spaces it can see */
  function objFlush(): void {
    const retry = core.flushObjOutbox(
      {
        deliveries: (d) => {
          while (d.endpoints.length) {
            wake(d.endpoints[0]!)
            d.endpoints.shift()
          }
          notifyFleet({ type: "message", id: d.id, thread: `obj:${d.via}`, kind: "status", from: d.from, to: d.addresses, hop: 0, via: d.via })
        },
        chats: (entry) => {
          if ("start" in entry) return objChatStart(entry.start, "local")
          if ("end" in entry) return objChatStop(entry.end.chat, entry.end.endpoint)
          const readers = [...connections].filter((c) => {
            if (!c.data.objWatch || c.data.closed) return false
            const caller = objWatchCaller(c)
            return caller && core.objectives.chatReader(caller, entry.message.chat)
          })
          const { chat, message } = entry.message
          for (const c of readers) write(c, { jsonrpc: "2.0", method: "obj_chat", params: { chat, message } })
        },
        events: (e) => {
          // Finish every lookup before the first watcher sees this event.
          const frames = []
          for (const c of connections) {
            if (!c.data.objWatch || c.data.closed || (c.data.objWatch !== "all" && !c.data.objWatch.has(e.space))) continue
            const caller = objWatchCaller(c)
            if (!caller || !core.objectives.sees(caller, e.space)) continue
            const item = e.item ? core.objectives.itemFor(caller, e.item) : null
            frames.push({ c, params: { space: e.event.space, seq: e.seq, event: core.objectives.eventFor(caller, e.event), ...(item ? { item } : {}) } })
          }
          for (const { c, params } of frames) write(c, { jsonrpc: "2.0", method: "obj", params })
        },
      },
      "chats",
      (queue, attempts, dropped, error) =>
        log(`relay broker: objectives ${queue} entry ${dropped ? "dropped" : "kept"} after attempt ${attempts}: ${thrownText(error)}`),
    )
    if (retry && !closing) {
      objRetry ??= setTimeout(() => {
        objRetry = undefined
        objFlush()
      }, FederatedCore.OBJ_RETRY_MS)
    } else if (objRetry) {
      clearTimeout(objRetry)
      objRetry = undefined
    }
  }

  /** whether `address` names a topic of the org's hub, which this broker forwards; refused when it has no hub or the hub serves no topics */
  function globalTopic(address: unknown): boolean {
    if (typeof address !== "string" || parseTopic(address, ["me", "local", core.user]).org === null) return false
    if (!bridge) throw new RelayError("not_found", `no topic ${address.trim()}: this broker is not linked to a hub (${CLI_NAME} cloud enable)`)
    if (!bridge.topics?.() || !bridge.topicForward)
      throw new RelayError("unavailable", `the hub does not serve topics, so ${address.trim()} cannot be reached; local topics are local/#<name>`)
    return true
  }

  /** a method on a global topic, sent to the hub as the connection's endpoint: a lineage shell only narrows there too */
  function forwardTopic(s: Conn<Connection>, method: string, params: Record<string, unknown>): Promise<unknown> {
    const from = s.data.lineage ?? s.data.endpoint ?? core.humanId()
    const narrow = s.data.lineage !== undefined && s.data.own !== true
    return bridge!.topicForward!(from, method, params, { ...(s.data.tty === undefined ? {} : { tty: atTerminal(s) }), ...(narrow ? { narrow } : {}) })
  }

  /** held messages are reviewed only by the human at a terminal: never an agent, a script or a relay message */
  function reviewer(s: Conn<Connection>, params: Record<string, unknown>): Record<string, unknown> {
    if (!atTerminal(s)) throw new RelayError("unauthorized", "only your human at a terminal reviews held messages")
    return params
  }

  async function list(s: Conn<Connection>, params: Record<string, unknown>, viewer: string | undefined) {
    const pending = new Map<string, number>()
    const filters = { ...(params as Parameters<FederatedCore["list"]>[0]), viewer, peekable: viewer === undefined }
    const query = "query" in params
    const legacy = query && s.data.legacy === true
    const listed = query
      ? core.searchList(params.query, filters, legacy, sessionPresence(), pending)
      : { endpoints: core.list(filters, sessionPresence(), true, pending) }
    if (pending.size) {
      const rows = await reader.sample([...pending.values()], true, s.data.hookDeadline)
      if (!s.data.closed && viewerOf(s) === undefined) core.confirmUnattended(listed.endpoints, pending, rows, legacy)
    }
    return { ...listed, endpoints: await runners.enrich(listed.endpoints) }
  }

  /**
   * what any connection that said hello may read; an agent, or an observer on its lineage endpoint, sees only what that endpoint could message or
   * be messaged by, checks the policy only for pairs it could ask why about, and reads the policy's state but not its rules
   */
  function observe(s: Conn<Connection>, method: string, params: Record<string, unknown>): unknown {
    const viewer = viewerOf(s)
    switch (method) {
      case "list": {
        if (params.contacts === true) {
          if ("query" in params) throw new RelayError("invalid_params", "query cannot be combined with contacts")
          if (!bridge) throw new RelayError("unavailable", `this broker is not linked to a hub (${CLI_NAME} cloud enable), so it reaches no contacts`)
          return bridge.contacts().then((contacts) => ({ contacts }))
        }
        return list(s, params, viewer)
      }
      case "topics": {
        if (params.topic !== undefined && globalTopic(params.topic)) return forwardTopic(s, method, params)
        const local = core.topics(viewer ?? null, { topic: params.topic })
        if (params.topic !== undefined || !bridge?.topics?.() || !bridge.status().connected) return local
        return forwardTopic(s, method, {}).then(
          (global) => ({ topics: [...local.topics, ...((global as { topics?: TopicView[] }).topics ?? [])] }),
          (error) => {
            if (error instanceof RelayError && error.code === "unavailable") return local
            throw error
          },
        )
      }
      case "snapshot":
        return {
          ...core.snapshot(
            {
              all: params.all === true,
              historic: params.historic === true,
              activity: typeof params.activity === "number" ? params.activity : undefined,
              viewer,
            },
            sessionPresence(),
          ),
          broker: { ...brokerInfo(), hooks: { ...hooks } },
        }
      case "watch": {
        const snapshot = core.snapshot({ activity: 20, viewer }, sessionPresence())
        s.data.watching = true
        return { ...snapshot, broker: brokerInfo() }
      }
      case "log": {
        return {
          rows: core.log({
            since: params.since as number | undefined,
            limit: params.limit as number | undefined,
            scope: params.scope === true,
            judge: params.judge === true,
            peek: params.peek === true,
            viewer,
          }),
        }
      }
      case "policy": {
        const info = policyInfo()
        const text = actorOf(s).kind === "human" && info.state === "loaded" ? policyText : null
        return { ...info, policy: typeof text === "string" ? (JSON.parse(text) as unknown) : null }
      }
      case "policy_check": {
        if (viewer !== undefined) core.why(actorOf(s), String(params.from), String(params.to))
        const info = policyInfo()
        if (info.error) return { allowed: false, reason: info.error, file: policyFile }
        const reason = core.checkPolicy(String(params.from), String(params.to))
        return { allowed: reason === null, reason, file: policyFile }
      }
      case "cloud_status":
        return bridge?.status() ?? { enabled: false }
      case "bridge_relink":
        return relink()
    }
    throw new RelayError("method_not_found", `no method ${method}`)
  }

  /** rules, groups, grants, admins, peers, why and peeks, acting as the connection's actor */
  function scope(s: Conn<Connection>, method: string, params: Record<string, unknown>): unknown {
    const result = scopeCall(s, method, params)
    if (CHANGES_SCOPE.has(method) && params.action !== "ls" && params.action !== "show") bridge?.resync()
    return result
  }

  function scopeCall(s: Conn<Connection>, method: string, params: Record<string, unknown>): unknown {
    const actor = actorOf(s)
    switch (method) {
      case "rules":
        return core.scopeView(actor, optional(params, "endpoint"))
      case "rules_set":
        return core.rulesSet(
          actor,
          compact({
            endpoint: optional(params, "endpoint"),
            in: selectors(params, "in"),
            out: selectors(params, "out"),
            scope: optional(params, "scope") as ScopePreset | undefined,
            allow: selectors(params, "allow"),
          }),
        )
      case "rules_widen":
        return core.rulesWiden(actor, compact({ endpoint: required(params, "endpoint"), in: selectors(params, "in"), out: selectors(params, "out") }))
      case "rules_lift":
        return core.rulesLift(actor, { endpoint: required(params, "endpoint"), cap: required(params, "cap") })
      case "grant":
        if (s.data.observer && s.data.lineage) throw new RelayError("unauthorized", "this connection has no endpoint")
        return core.grant(actor, params as Parameters<FederatedCore["grant"]>[1])
      case "group":
        return core.group(actor, params as Parameters<FederatedCore["group"]>[1])
      case "topic_create":
        if (globalTopic(params.topic)) return forwardTopic(s, method, params)
        return core.topicCreate(actor, params)
      case "topic_add":
        if (globalTopic(params.topic)) return forwardTopic(s, method, params)
        return core.topicAdd(actor, params)
      case "topic_open":
        if (globalTopic(params.topic)) return forwardTopic(s, method, params)
        return core.topicOpen(actor, params)
      case "topic_rm":
        if (globalTopic(params.topic)) return forwardTopic(s, method, params)
        return core.topicRm(actor, params)
      case "admin":
        return core.admin(actor, params as Parameters<FederatedCore["admin"]>[1])
      case "peers":
        return {
          peers: core.peers(
            viewerOf(s) ?? s.data.endpoint!,
            { unverified: !atTerminal(s), all: params.all === true, historic: params.historic === true },
            sessionPresence(),
          ),
        }
      case "why":
        return core.why(actor, required(params, "from"), required(params, "to"))
      case "peek": {
        const via = core.viaPeek(actor, params.endpoint)
        if (via)
          return runners.enrich([via]).then(([view]) => ({
            endpoint: via.address,
            at: new Date().toISOString(),
            level: null,
            source: "status",
            turns: [],
            recent_tools: [],
            status: via.status,
            title: via.title,
            unread: 0,
            truncated: false,
            runner: view!.runner,
          }))
        return core.peek(actor, { endpoint: params.endpoint, turns: params.turns, full: params.full })
      }
      case "spawn_via":
        return core.spawnVia(s.data.endpoint!, params)
      case "peek_set":
        return core.peekSet(actor, { ...compact({ endpoint: optional(params, "endpoint") }), level: params.level })
      case "peek_who":
        return core.peekWho(actor, compact({ endpoint: optional(params, "endpoint") }))
      case "spawn_steers":
        return core.spawnSteers(actor, { grant: params.grant as string, take: params.take === true })
      case "spawn_end": {
        const via = core.endVia(actor, { endpoint: params.endpoint })
        if (via) return runners.stop(via.record).then((runner) => ({ ...(via.endpoint ? { endpoint: via.endpoint } : {}), held: false, runner }))
        const ended = core.spawnEnd(actor, { endpoint: params.endpoint })
        for (const c of connections) if (c.data.waker === ended.endpoint.id) c.end()
        if (!presenceMoved(ended.endpoint.id)) bridge?.changed(ended.endpoint.id)
        return ended
      }
      case "spawn_exit": {
        const { spawner, ...result } = core.spawnExit(
          actor,
          compact({
            grant: params.grant as string,
            code: params.code as number,
            output: params.output as string | undefined,
            stderr: params.stderr as string | undefined,
            unapplied: params.unapplied as string[] | undefined,
            exits: params.exits as number[] | undefined,
            started: params.started as boolean | undefined,
            run: params.run as number | undefined,
            reply_to: params.reply_to as string | undefined,
          }),
        )
        if (result.handback) {
          const message = core.delivered(spawner, result.handback)!
          wake(spawner)
          bridge?.local?.({
            id: message.id,
            thread: message.thread,
            kind: "handback",
            from: message.from.endpoint,
            to: [spawner],
            at: (options.now ?? Date.now)(),
          })
          notifyFleet({
            type: "message",
            id: message.id,
            thread: message.thread,
            kind: message.kind,
            from: message.from.address,
            to: [message.to],
            hop: message.hop,
          })
        }
        if (result.endpoint) {
          notifyFleet({ type: "status", endpoint: result.endpoint.address, status: result.endpoint.status })
          if ((known.get(result.endpoint.id) ?? "offline") !== result.endpoint.presence) presenceChanged(result.endpoint)
          else bridge?.changed(result.endpoint.id)
        }
        return result
      }
    }
    throw new RelayError("method_not_found", `no method ${method}`)
  }

  /** the reply, or pending at the deadline, or pending with `ended` once every recipient present at the send went offline without replying */
  async function awaitReply(s: Conn<Connection>, request: string, ms: number, sent?: SendResult): Promise<unknown> {
    const deadline = Date.now() + ms
    const present = sent?.deliveries.filter((d) => !d.offline).map((d) => d.endpoint)
    const untrack = present && core.trackMailEndpoints(present)
    try {
      for (;;) {
        if (inputEnded(s)) return { ...sent, id: request, pending: true }
        if (closing) throw new RelayError("unauthorized", BROKER_STOPPING)
        const me = s.data.endpoint!
        const reply = core.replyTo(me, request)
        if (reply) {
          core.ack(me, [reply.seq])
          return { ...sent, id: request, reply }
        }
        if (core.requestExpired(request)) return { ...sent, id: request, expired: true }
        const ended = core.requestEnded(me, request, present)
        if (ended) return { ...sent, id: request, pending: true, ended }
        if (Date.now() >= deadline) return { ...sent, id: request, pending: true }
        await waiter(s, Math.min(ASK_RECHECK_MS, deadline - Date.now()), { kind: "reply", request }).promise
      }
    } finally {
      untrack?.()
    }
  }

  async function logStopFailure(line: string) {
    try {
      await log(line)
    } catch {}
  }

  async function stop(): Promise<void> {
    if (stopping) return stopping
    stopping = (async () => {
      closing = true
      for (const waiter of registrationWaiters.values()) waiter.done()
      launches.close()
      try {
        stopProviderFrames?.()
        if (principalTimer) clearInterval(principalTimer)
        if (providerRetry) clearInterval(providerRetry)
        clearInterval(sweeper)
        if (objRetry) clearTimeout(objRetry)
        clearInterval(presenceTimer)
        clearInterval(ownership)
        tasks.stop()
        wakers?.stop()
        // started in an executor, so a stop that throws is a rejection like any other
        const unlinked = new Promise<void>((resolve) => resolve(bridge?.stop())).catch((error: unknown) =>
          logStopFailure(`relay broker: the link did not stop: ${thrownText(error)}`),
        )
        if (idleTimer) clearTimeout(idleTimer)
        for (const set of [...waiters.values()]) for (const fn of [...set.keys()]) fn()
        const deadline = Date.now() + PENDING_GRACE_MS
        while (pending > 0 && Date.now() < deadline) await sleep(5)
        await Promise.race([Promise.all([judge.settled(), unlinked]), sleep(Math.max(0, deadline - Date.now()))])
        await Promise.all([...connections].map((s) => s.finish()))
      } catch (error) {
        void logStopFailure(`relay broker: the stop did not run to its end: ${thrownText(error)}`)
        for (const s of [...connections]) {
          try {
            if (s.socket) s.socket.destroy()
            else s.end()
          } catch {}
        }
      } finally {
        releaseState()
      }
    })()
    return stopping
  }

  /** gives up the socket path, the database and the lock, each whatever became of the others */
  function releaseState() {
    const steps = [
      closeListener,
      () => {
        if (bound && sameFile(socket, bound)) unlinkSync(socket)
      },
      () => {
        if (socket !== join(dir, "relay.sock") && ownsBrokerLock(lock)) rmdirSync(dirname(socket))
      },
      () => db.close(),
      () => releaseBrokerLock(lock),
    ]
    for (const step of steps) {
      try {
        step()
      } catch {}
    }
    resolveStopped()
  }

  activity()
  return { socket, core, bridge, judge, policyFile, stopped, stop }
}

/** what a log line says of something thrown, whatever it is; never throws */
function thrownText(error: unknown): string {
  try {
    return String(error instanceof Error ? error.message : error)
  } catch {
    return "a value with no text"
  }
}

type Compact<T> = { [K in keyof T as undefined extends T[K] ? never : K]: T[K] } & {
  [K in keyof T as undefined extends T[K] ? K : never]?: Exclude<T[K], undefined>
}

/** a test hook's value, read only while `SCP_TEST_HOOKS=1`, so a production variable never sets one */
function testHook(env: Record<string, string | undefined>, name: string): string | undefined {
  return env.SCP_TEST_HOOKS === "1" ? env[name] : undefined
}

function testChatGrace(env: Record<string, string | undefined>): number | undefined {
  const raw = testHook(env, "SCP_TEST_CHAT_GRACE_MS")
  if (!raw || !/^\d+$/.test(raw)) return
  const ms = Number(raw)
  return ms > 0 && ms <= 2 ** 31 - 1 ? ms : undefined
}

function testChatCommand(env: Record<string, string | undefined>): string[] | undefined {
  const raw = testHook(env, "SCP_TEST_OBJ_CHAT_COMMAND")
  if (!raw) return
  try {
    const command: unknown = JSON.parse(raw)
    if (Array.isArray(command) && command.every((arg) => typeof arg === "string")) return command
  } catch {
    return
  }
}

/** `fields` without the ones that are undefined, for the optional parameters the core takes */
function compact<T extends object>(fields: T): Compact<T> {
  return Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== undefined)) as Compact<T>
}

function optional(params: Record<string, unknown>, key: string): string | undefined {
  const value = params[key]
  if (value === undefined || value === null) return undefined
  if (typeof value !== "string") throw new RelayError("invalid_params", `${key} must be a string`)
  return value
}

function required(params: Record<string, unknown>, key: string): string {
  const value = optional(params, key)
  if (!value) throw new RelayError("invalid_params", `${key} is required`)
  return value
}

function selectors(params: Record<string, unknown>, key: string): string[] | undefined {
  const value = params[key]
  if (value === undefined || value === null) return undefined
  if (!Array.isArray(value) || !value.every((v) => typeof v === "string")) throw new RelayError("invalid_params", `${key} must be a list of selectors`)
  return value as string[]
}

export function isAttachmentRootDirectory(path: string, platform = process.platform): boolean {
  return (platform === "win32" ? win32 : posix).parse(path).root === path
}

export function attachmentRoots(
  candidates: () => readonly (string | undefined)[],
  homes: readonly (() => string)[],
  platform = process.platform,
  realpath: (path: string) => string = realpathSync,
): string[] {
  function realOrSelf(path: string): string {
    try {
      return realpath(path)
    } catch {
      return path
    }
  }

  const tooWide = new Set(homes.map((home) => realOrSelf(home())))
  const paths = platform === "win32" ? win32 : posix
  return candidates()
    .filter((r): r is string => typeof r === "string" && paths.isAbsolute(r))
    .map(realOrSelf)
    .filter((r) => !tooWide.has(r) && !isAttachmentRootDirectory(r, platform))
}

/** `SCP_HISTORIC_AFTER_S`: seconds, or `Infinity`; undefined when unset or unreadable */
export function historicAfter(raw: string | undefined): number | undefined {
  if (raw?.trim() === "Infinity") return Number.POSITIVE_INFINITY
  const n = raw === undefined || raw.trim() === "" ? Number.NaN : Number(raw)
  return Number.isFinite(n) && n > 0 ? n : undefined
}

/** the legacy daily cap override */
export function dailyCap(raw: string | undefined): number {
  const n = Number(raw)
  return Number.isInteger(n) && n > 0 ? n : Infinity
}

export function brokerLimits(env: Record<string, string | undefined>): Partial<RateLimits> {
  const base = env.XDG_CONFIG_HOME || (env.HOME ? join(env.HOME, ".config") : undefined)
  const path = base ? join(base, "scp", "config.json") : undefined
  let config: Record<string, number> = {}
  try {
    const raw = path ? JSON.parse(readFileSync(path, "utf8")) : {}
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) throw new Error(`${path}: config must be a JSON object`)
    if (raw.limits !== undefined) config = parseLimits(raw.limits, Object.keys(RATE_LIMITS), path ?? "config.json")
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error
  }
  const legacy = dailyCap(env.SCP_DAILY_CAP)
  return {
    ...config,
    ...(Number.isFinite(legacy) ? { userPerDay: legacy } : {}),
    ...(env.SCP_LIMITS !== undefined ? parseLimits(JSON.parse(env.SCP_LIMITS), Object.keys(RATE_LIMITS), "SCP_LIMITS") : {}),
  }
}
