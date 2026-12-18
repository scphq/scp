import { spawn } from "node:child_process"
import { closeSync, openSync, statSync, truncateSync } from "node:fs"
import { join } from "node:path"
import { brokerStopping, checkBrokerReplay, CLI_NAME, type EndpointView, RelayError, type ScopePreset, withoutLocal } from "@scp-dev/core"
import {
  type BrokerInfo,
  BrokerUnavailable,
  CONNECT_BUDGET_MS,
  type Hello,
  type HelloResult,
  connectBroker,
  privateDir,
  RelayClient,
  relayDir,
} from "@scp-dev/broker"
import {
  CODEX_THREAD,
  codexShell,
  detectHarness,
  harnessAt,
  harnessVariant,
  inferring,
  harnessLineage,
  hiddenHarness,
  labelsFor,
  lineage,
  type PsCommTable,
  readPsTable,
  SHELL_PS_TIMEOUT_MS,
  readShimBinding,
  sessionKey,
} from "./identity"
import { nativeBroker, nativeDaemonEnv } from "./native"
import { membership } from "./session"
import { parseSeconds, SELF } from "./term"
import type { RelayTransport } from "./remote"

export class RelayUsage extends Error {}

export const OPTIONS = {
  cloud: { type: "boolean" },
  machine: { type: "string" },
  token: { type: "string" },
  label: { type: "string" },
  "no-browser": { type: "boolean" },
  json: { type: "boolean" },
  channels: { type: "boolean" },
  "cowork-only": { type: "boolean" },
  write: { type: "boolean" },
  print: { type: "boolean" },
  "block-stop-on-unread": { type: "boolean" },
  "push-wait": { type: "string" },
  all: { type: "boolean" },
  as: { type: "string" },
  harness: { type: "string" },
  wait: { type: "string" },
  ack: { type: "boolean" },
  keep: { type: "boolean" },
  "reply-to": { type: "string" },
  "require-reply": { type: "boolean" },
  thread: { type: "string" },
  private: { type: "boolean" },
  attach: { type: "string", multiple: true },
  tool: { type: "string" },
  summary: { type: "string" },
  since: { type: "string" },
  limit: { type: "string" },
  idle: { type: "string" },
  policy: { type: "string" },
  human: { type: "boolean" },
  help: { type: "boolean", short: "h" },
  scope: { type: "string" },
  tree: { type: "boolean" },
  roots: { type: "boolean" },
  contacts: { type: "boolean" },
  activity: { type: "boolean" },
  in: { type: "string" },
  out: { type: "string" },
  allow: { type: "string", multiple: true },
  rules: { type: "string" },
  group: { type: "string" },
  under: { type: "string" },
  ttl: { type: "string" },
  labels: { type: "string" },
  "handback-bytes": { type: "string" },
  "no-push": { type: "boolean" },
  durable: { type: "boolean" },
  "no-durable": { type: "boolean" },
  bg: { type: "boolean" },
  fg: { type: "boolean" },
  name: { type: "string" },
  title: { type: "string" },
  judge: { type: "boolean" },
  redacted: { type: "boolean" },
  reason: { type: "string" },
  turns: { type: "string" },
  full: { type: "boolean" },
  who: { type: "boolean" },
  peek: { type: "string" },
  endpoint: { type: "string" },
  "take-over": { type: "boolean" },
  "dry-run": { type: "boolean" },
  live: { type: "boolean" },
  check: { type: "boolean" },
  parent: { type: "string" },
  via: { type: "string" },
  wake: { type: "string" },
  eta: { type: "string" },
  ref: { type: "string" },
  gone: { type: "boolean" },
  "secret-env": { type: "string" },
  clear: { type: "boolean" },
  open: { type: "boolean" },
  restricted: { type: "boolean" },
  unrestricted: { type: "boolean" },
  retain: { type: "string" },
  "no-sub": { type: "boolean" },
  pub: { type: "boolean" },
  rm: { type: "boolean" },
  replay: { type: "boolean" },
  mute: { type: "boolean" },
  unmute: { type: "boolean" },
  obj: { type: "string" },
  "obj-kind": { type: "string" },
  "no-obj": { type: "boolean" },
  roster: { type: "string" },
  "roster-space": { type: "string" },
  repo: { type: "string", multiple: true },
  apply: { type: "boolean" },
  fresh: { type: "boolean" },
  "pr-source": { type: "string" },
  once: { type: "boolean" },
  interval: { type: "string" },
  kind: { type: "string" },
  space: { type: "string" },
  state: { type: "string" },
  status: { type: "string" },
  prio: { type: "string" },
  estimate: { type: "string" },
  due: { type: "string" },
  start: { type: "string" },
  target: { type: "string" },
  owner: { type: "string" },
  agent: { type: "string" },
  cycle: { type: "string" },
  body: { type: "string" },
  view: { type: "string" },
  cursor: { type: "string" },
  release: { type: "boolean" },
  steal: { type: "boolean" },
  "if-version": { type: "string" },
  comments: { type: "boolean" },
  links: { type: "boolean" },
  events: { type: "boolean" },
  children: { type: "boolean" },
  canceled: { type: "boolean" },
  comment: { type: "string" },
  blocks: { type: "string" },
  "blocked-by": { type: "string" },
  related: { type: "string" },
  duplicate: { type: "string" },
  health: { type: "string" },
  off: { type: "boolean" },
  unread: { type: "boolean" },
  read: { type: "string" },
  "read-all": { type: "boolean" },
  access: { type: "string" },
  timezone: { type: "string" },
  org: { type: "boolean" },
  archived: { type: "boolean" },
  role: { type: "string" },
} as const

export type Option = keyof typeof OPTIONS
export type Values = Partial<Record<Option, string | boolean | string[]>>
export const SPAWN_OPTIONS: Option[] = [
  "as",
  "harness",
  "human",
  "name",
  "title",
  "scope",
  "rules",
  "in",
  "out",
  "allow",
  "group",
  "under",
  "ttl",
  "labels",
  "peek",
  "handback-bytes",
  "no-push",
  "bg",
  "fg",
  "via",
  "idle",
  "durable",
  "no-durable",
  "obj",
  "obj-kind",
  "no-obj",
]

export const OBSERVE = new Set([
  "list",
  "find",
  "status",
  "watch",
  "log",
  "policy",
  "machines",
  "rules",
  "group",
  "admin",
  "spawn-env",
  "spawn",
  "why",
  "peek",
  "set-peek",
  "topic",
  "obj",
  "space",
  "initiative",
  "cycle",
])
export const CLOUD_OBSERVE = new Set(["list", "status", "watch", "log", "machines"])
export const GRANT_TOKEN = /^krt_[0-9a-f]{64}$/

const DAEMON_ENV = [
  "PATH",
  "LANG",
  "LC_ALL",
  "LC_CTYPE",
  "TZ",
  "TMPDIR",
  "USER",
  "LOGNAME",
  "SCP_IDLE",
  "HOME",
  "XDG_CONFIG_HOME",
  "SCP_TOKEN",
  "SCP_RELAY",
  "SCP_MACHINE",
  "SCP_RUNNERS_FILE",
  "CODEX_HOME",
  "SCP_CODEX_BIN",
  "SCP_OPEN_BIN",
  "SCP_LSOF_BIN",
  "SCP_FUSER_BIN",
  "SCP_NATIVE",
  "SCP_SWARM_BIN",
  "SCP_CLAUDE_BG_EVERY_S",
  "SCP_BRIDGE_PARKED_MS",
  "SCP_STORE",
]
const LOG_MAX_BYTES = 1024 * 1024

/** the fixed environment a started broker for `dir` gets: `SCP_DIR` and the variables of `base` it keeps, `SCP_NATIVE` among them */
export function daemonEnv(dir: string, base: Record<string, string | undefined> = process.env): Record<string, string> {
  const env: Record<string, string> = { SCP_DIR: dir }
  for (const key of DAEMON_ENV) if (base[key] !== undefined) env[key] = base[key]
  return env
}

/** the broker for `dir`, detached, with a fixed environment and its stderr in broker.log; the native one unless SCP_NATIVE is 0 or mcp */
export function startDaemon(dir: string): void {
  privateDir(dir)
  const logFile = join(dir, "broker.log")
  if ((statSync(logFile, { throwIfNoEntry: false })?.size ?? 0) > LOG_MAX_BYTES) truncateSync(logFile, 0)
  const log = openSync(logFile, "a", 0o600)
  try {
    const env = daemonEnv(dir)
    const native = nativeBroker()
    const argv = native ? [native, "daemon"] : [...SELF, "daemon"]
    const child = spawn(argv[0]!, argv.slice(1), {
      detached: true,
      stdio: ["ignore", log, log],
      env: native ? nativeDaemonEnv(env) : env,
      cwd: dir,
    })
    child.unref()
  } finally {
    closeSync(log)
  }
}

export type Identity = {
  as?: string | undefined
  harness?: string | undefined
  human?: boolean | undefined
  cloud?: boolean | undefined
  machine?: string | undefined
}

type Streams = Record<"stdin" | "stdout" | "stderr", { isTTY?: boolean }>

/** a terminal is attached when stdin is one, or, while the body does not come from stdin, when stdout or stderr is */
export function terminalAttached(streams: Streams, bodyFromStdin: boolean): boolean {
  if (streams.stdin.isTTY === true) return true
  return !bodyFromStdin && (streams.stdout.isTTY === true || streams.stderr.isTTY === true)
}

/** how a command came to act as an endpoint: `--as` (or $SCP_NAME), the lineage of this shell's harness process, or the human inbox */
export type Bound = "as" | "lineage" | "human"

export type Opened = {
  client: RelayTransport
  me: EndpointView | null
  broker: BrokerInfo | null
  where: string
  bound: Bound | null
  harnessPid?: number | undefined
  /** what the broker or hub said it serves in `hello` */
  capabilities?: string[] | undefined
  /**
   * the page size objectives listings ask for: the `objPageMax` a hub's `hello` reported, at most 200; none through a broker, which may
   * forward a listing to a hub with a lower one, so listings leave `limit` out and follow the cursor
   */
  objPageMax?: number | undefined
  /** the limits `hello` reported */
  limits?: Record<string, unknown> | undefined
}

/** the page size objectives listings ask for under the limits a `hello` reported */
export function objPageMax(limits: Record<string, unknown> | null | undefined): number {
  const max = limits?.objPageMax
  return typeof max === "number" && Number.isInteger(max) && max >= 1 ? Math.min(max, 200) : 200
}

/** an --as handle: a local handle, with a leading `local/` or `me/` dropped */
export function localHandle(raw: string): string {
  const handle = withoutLocal(raw)
  if (!handle) throw new RelayUsage(`--as ${raw} names your own human inbox: use --human`)
  if (handle.includes("/")) throw new RelayUsage(`--as names a local handle, not ${JSON.stringify(raw)}`)
  return handle
}

/**
 * this shell's process walk: the lineage keys, the harness walk it claims with and the harness its nearest harness process runs;
 * `unread` when ps failed, so the walk is empty for want of a table rather than of a harness
 */
export type Walk = { keys: string[]; self: string[]; harness?: string | undefined; unread?: true }

/** what a shell whose process table read failed is told */
export const PS_UNREAD = "could not read the process table (ps failed or timed out), so this shell's harness process is unknown; retry"

/** with no `given` table this reads one; a given undefined is a failed read, never read again */
export function walkNow(env = process.env, pid = process.ppid, ...given: [table?: PsCommTable | undefined]): Walk {
  const table = given.length ? given[0] : readPsTable(SHELL_PS_TIMEOUT_MS)
  const keys = table ? lineage(pid, table) : []
  const self = table ? harnessLineage(pid, table) : []
  if (!self.length && codexShell(env)) {
    const binding = readShimBinding(env, pid, table)
    if (binding) {
      const bound = [...keys, binding.process]
      return { keys: bound, self: bound, harness: binding.harness }
    }
  }
  const harnessPid = Number(/^pid:(\d+)/.exec(self.at(-1) ?? "")?.[1])
  const provider = self.length ? harnessAt(harnessPid, table, env) : undefined
  const harness = provider ? harnessVariant(provider, env, harnessPid, () => table) : undefined
  return { keys, self, ...(harness ? { harness } : {}), ...(table ? {} : { unread: true as const }) }
}

/**
 * the broker for `dir`, started when none runs, except from a codex shell, whose sandbox would hold the daemon too. There a broker it cannot
 * reach is a usage error naming `tool`, the MCP tool that does the same from outside the sandbox (the scp MCP server runs outside it), or the
 * codex setting that opens the socket
 */
export async function connectShell(dir: string, tool: string, codex: boolean): Promise<RelayClient> {
  try {
    return await connectBroker(dir, codex ? undefined : () => startDaemon(dir))
  } catch (error) {
    if (!(error instanceof BrokerUnavailable) || !codex || error.busy) throw error
    throw new RelayUsage(
      `${error.message}. In a codex sandbox use ${tool} instead: the scp MCP server runs outside the sandbox. Or let the sandbox reach the socket (codex: sandbox_workspace_write.network_access = true)`,
    )
  }
}

/** Bounds connection setup, including a broker that accepts but never answers. The caller keeps only a successful connection. */
export async function connectWithin<T>(budget: number, connect: () => Promise<RelayClient>, setup: (client: RelayClient) => Promise<T>): Promise<T> {
  const late = new BrokerUnavailable("the relay broker did not answer in time")
  if (budget <= 0) throw late
  let client: RelayClient | undefined
  let expired = false
  let timer: ReturnType<typeof setTimeout> | undefined
  const timeout = new Promise<never>((_, reject) => {
    timer = setTimeout(() => {
      expired = true
      reject(late)
    }, budget)
  })
  const ready = async () => {
    const next = await connect()
    if (expired) {
      next.close()
      throw late
    }
    client = next
    return setup(next)
  }
  try {
    return await Promise.race([ready(), timeout])
  } catch (error) {
    client?.close()
    throw error
  } finally {
    clearTimeout(timer)
  }
}

const RETIRED_CLOSE_MS = 5_000

export function findUnavailable(): RelayError {
  return new RelayError("unavailable", `${CLI_NAME} find needs a newer local broker. Update the broker or run ${CLI_NAME} list.`)
}

/** The typed RelayClient methods all go through request, including calls made after a reconnect. */
export class CommandClient extends RelayClient {
  lostAck = false
  private opening: Promise<RelayClient> | undefined
  private ended = false
  private readonly callbacks: Parameters<RelayClient["onNotification"]>[0][] = []
  private readonly active = new Map<RelayClient, { count: number; timer?: ReturnType<typeof setTimeout> }>()

  constructor(
    private current: RelayClient,
    private readonly reconnect: () => Promise<RelayClient>,
  ) {
    super()
  }

  private async send<T>(client: RelayClient, method: string, params: object): Promise<T> {
    if (method === "list" && "query" in params && !client.agentSearch) throw findUnavailable()
    const active = this.active.get(client) ?? { count: 0 }
    this.active.set(client, active)
    active.count++
    try {
      return await client.request<T>(method, params)
    } finally {
      if (--active.count === 0) {
        this.active.delete(client)
        if (active.timer) {
          clearTimeout(active.timer)
          client.close()
        }
      }
    }
  }

  private async replace(first: RelayClient): Promise<RelayClient> {
    if (first !== this.current) return this.current
    const active = this.active.get(first)
    if (!active) first.close()
    else if (!active.timer) {
      active.timer = setTimeout(() => first.close(), RETIRED_CLOSE_MS)
      active.timer.unref?.()
    }
    const next = await this.reconnect()
    if (this.ended) {
      next.close()
      throw new Error("the relay connection was closed")
    }
    for (const fn of this.callbacks) next.onNotification(fn)
    this.current = next
    return next
  }

  override async request<T = unknown>(method: string, params: object = {}): Promise<T> {
    if (this.ended) throw new Error("the relay connection was closed")
    const first = this.current
    if (!first.closed && !this.opening && !this.active.get(first)?.timer) {
      try {
        return await this.send<T>(first, method, params)
      } catch (error) {
        checkBrokerReplay(method, params, error, this.ended)
        if (this.ended) throw error
        if (method === "ack" && !brokerStopping(error)) this.lostAck = true
      }
    }
    this.opening ??= this.replace(first).finally(() => (this.opening = undefined))
    const next = await this.opening
    try {
      return await this.send<T>(next, method, params)
    } catch (error) {
      checkBrokerReplay(method, params, error, true)
      throw error
    }
  }

  override onNotification(fn: Parameters<RelayClient["onNotification"]>[0]) {
    this.callbacks.push(fn)
    this.current.onNotification(fn)
  }

  override get closed() {
    return this.ended || this.current.closed
  }

  override get agentSearch() {
    return this.current.agentSearch
  }

  override close() {
    this.ended = true
    for (const [client, { timer }] of this.active) {
      clearTimeout(timer)
      if (client !== this.current) client.close()
    }
    this.current.close()
  }
}

export async function openCommand(connect: () => Promise<RelayClient>, params: Hello) {
  const greet = async (client: RelayClient) => ({ client, hello: await client.hello(params) })
  const retry = () => connectWithin(CONNECT_BUDGET_MS, connect, greet)
  const initial = await connect()
  const opened = await greet(initial).catch((error: unknown) => {
    initial.close()
    if (!brokerStopping(error)) throw error
    return retry()
  })
  const reconnect = async () => {
    const next = await retry()
    if (next.hello.endpoint?.id !== opened.hello.endpoint?.id || (opened.hello.grant_bound && !next.hello.grant_bound)) {
      next.client.close()
      throw new Error("the relay broker did not bind the same endpoint on reconnect")
    }
    opened.hello = next.hello
    return next.client
  }
  opened.client = new CommandClient(opened.client, reconnect)
  return opened
}

/** an `--as` claim's harness: --harness or $SCP_HARNESS, else the harness this shell's walk or environment shows, else cli */
export function claimHarness(values: Identity, env: Record<string, string | undefined>, walk: Walk | undefined): string {
  const explicit = values.harness ?? env.SCP_HARNESS
  if (explicit) return explicit
  if (!inferring(env)) return "cli"
  return harnessVariant(walk?.harness ?? detectHarness(env) ?? "cli", env, process.ppid, walk?.unread ? () => undefined : undefined)
}

export async function open(verb: string, values: Identity, cwd: string, bodyFromStdin: boolean, walk?: Walk): Promise<Opened> {
  const named = values.as ?? process.env.SCP_NAME
  const tty = terminalAttached(process, bodyFromStdin)
  if (named && values.human) throw new RelayUsage("--human and --as (or $SCP_NAME) name two identities; pick one")
  const grant = process.env.SCP_GRANT || undefined
  const cloud = values.cloud || process.env.SCP_TRANSPORT === "cloud" || verb === "machines"
  if (grant !== undefined) {
    if (!GRANT_TOKEN.test(grant)) {
      throw new RelayUsage(
        `$SCP_GRANT is not one spawn-env grant: pass spawn-env's lines as separate words: env $(${CLI_NAME} spawn-env ...) cmd; in zsh env \${=G} cmd`,
      )
    }
    if (values.human) throw new RelayUsage("--human and $SCP_GRANT name two identities: unset the grant to act as local/")
    if (cloud) throw new RelayUsage("a spawn-env grant is for this machine's relay broker, not the cloud transport")
  }
  if (cloud) {
    if (!named && !values.human && !tty && !OBSERVE.has(verb)) {
      throw new RelayUsage(
        `${CLI_NAME} ${verb} needs an identity: --as HANDLE (or $SCP_NAME) for an agent, or --human for your own inbox local/ (no terminal is attached, so local/ is not assumed)`,
      )
    }
    const { machineName, openCloud } = await import("./remote")
    const handle = named ? localHandle(named) : undefined
    const claim = handle
      ? {
          handle,
          harness: claimHarness(values, process.env, walk ?? walkNow()),
          cwd,
          ...(process.env.SCP_PARENT ? { parent: process.env.SCP_PARENT } : {}),
          labels: labelsFor(process.env, machineName(values.machine)),
        }
      : undefined
    const observe = !handle && !values.human && CLOUD_OBSERVE.has(verb)
    return {
      ...(await openCloud({
        ...(values.machine !== undefined ? { machine: values.machine } : {}),
        ...(handle ? { handle } : {}),
        ...(claim ? { claim } : {}),
        tty,
        observe,
      })),
      broker: null,
      bound: handle ? "as" : observe ? null : "human",
    }
  }
  if (values.machine !== undefined) throw new RelayUsage("--machine names the machine of the cloud transport: add --cloud")
  const here = walk ?? walkNow()
  const { keys, self, unread } = here
  const joined = !values.as && named && self.length ? membership(process.env, sessionKey(process.env, self.at(-1)!)) : {}
  const handle = "handle" in joined && joined.handle ? joined.handle : named ? localHandle(named) : undefined
  const harnessPid = self.length ? Number(/^pid:(\d+)/.exec(self.at(-1)!)?.[1]) : undefined
  const codex = codexShell(process.env, here.harness)
  const thread = codex ? process.env.CODEX_THREAD_ID : undefined
  const lineageClaim = keys.length ? { lineage: keys, ...(thread && CODEX_THREAD.test(thread) ? { harness_session: thread } : {}) } : {}
  const dir = relayDir()
  const tool = "the scp MCP tools (relay_*)"
  let client: RelayClient | undefined
  const greet = async (params: Hello): Promise<HelloResult> => {
    const opened = await openCommand(() => connectShell(dir, tool, codex), params)
    client = opened.client
    return opened.hello
  }
  try {
    let bound: Bound | null
    let hello: HelloResult
    if (handle) {
      bound = "as"
      hello = await greet({
        claim: {
          handle,
          exact: true,
          harness: claimHarness(values, process.env, here),
          cwd,
          ...(process.env.SCP_PARENT ? { parent: process.env.SCP_PARENT } : {}),
          ...(process.env.SCP_UNDER ? { under: process.env.SCP_UNDER } : {}),
          labels: labelsFor(process.env),
          ...lineageClaim,
          ...(grant ? { grant } : {}),
        },
        ...(self.length ? { self } : {}),
        brief: true,
      })
    } else if (grant) {
      hello = await greet({ observe: true, ...lineageClaim, ...(self.length ? { self } : {}), grant, cwd, brief: true })
      if (!hello.grant_bound) throw new RelayUsage(`the running ${CLI_NAME} broker does not check spawn-env grants: let it exit (it stops when idle) and retry`)
      bound = "lineage"
    } else if (values.human || tty) {
      hello = await greet({ human: true, tty, cwd, brief: true, ...lineageClaim })
      bound = hello.endpoint?.kind === "human" ? "human" : "lineage"
    } else {
      hello = await greet({ observe: true, ...lineageClaim, ...(self.length ? { self } : {}), cwd, brief: true })
      bound = hello.endpoint ? "lineage" : null
      if (!hello.endpoint && !OBSERVE.has(verb)) {
        if (unread) throw new RelayUsage(`${CLI_NAME} ${verb}: ${PS_UNREAD}, or pass --as HANDLE or --human`)
        const table = readPsTable(SHELL_PS_TIMEOUT_MS)
        if (table && hiddenHarness(process.ppid, table))
          throw new RelayUsage(`${CLI_NAME} ${verb}: sandbox pid namespace: this shell cannot see its harness; use the scp MCP tools`)
        throw new RelayUsage(
          `${CLI_NAME} ${verb}: no relay agent runs this shell's harness process (${harnessPid ? `pid ${harnessPid}` : "none found"}); ${CLI_NAME} join <name> puts this session on the relay, or pass --as HANDLE or --human (no terminal is attached, so local/ is not assumed)`,
        )
      }
    }
    return {
      client: client!,
      me: hello.endpoint,
      broker: hello.broker,
      where: brokerLine(hello.broker),
      bound,
      harnessPid,
      capabilities: hello.capabilities,
      limits: hello.limits ?? undefined,
    }
  } catch (error) {
    client?.close()
    if (unread && error instanceof RelayError && error.code === "unauthorized" && !brokerStopping(error))
      throw new RelayError(error.code, `${error.message}; ${PS_UNREAD}`, error.retryAfterS, error.detail)
    throw error
  }
}

export function localClient(client: RelayTransport, broker: BrokerInfo | null, verb: string): RelayClient {
  if (!broker) throw new RelayUsage(`${CLI_NAME} ${verb} is the local broker's; it has no --cloud form`)
  return client as RelayClient
}

export function brokerLine(broker: BrokerInfo, engine?: string): string {
  const policy =
    broker.policy.state === "open"
      ? `no policy at ${broker.policy.file}, open`
      : broker.policy.state === "loaded"
        ? `policy ${broker.policy.file}`
        : `policy ${broker.policy.file} unusable, sends refused`
  return `broker ${broker.socket} (pid ${broker.pid}${engine ? `, engine ${engine}` : ""}); ${policy}`
}

/** `a,b, c` as a selector list; repeated flags add up */
export function selectorList(value: string | string[] | boolean | undefined): string[] | undefined {
  if (value === undefined || typeof value === "boolean") return undefined
  return (Array.isArray(value) ? value : [value])
    .flatMap((v) => v.split(","))
    .map((v) => v.trim())
    .filter(Boolean)
}

const PRESETS = new Set(["open", "tree", "parent", "none"])

export function preset(value: string | string[] | boolean | undefined): ScopePreset | undefined {
  if (value === undefined) return undefined
  if (typeof value !== "string" || !PRESETS.has(value)) throw new RelayUsage("--scope takes open, tree, parent or none")
  return value as ScopePreset
}

export function peekGrant(value: Values["peek"]): { peek?: "local" } {
  if (value === undefined) return {}
  if (value !== "local") throw new RelayUsage(`--peek takes local (peekable on this machine from its start), not ${JSON.stringify(value)}`)
  return { peek: "local" }
}

export function grantParams(values: Values): Parameters<RelayClient["grant"]>[0] & { peek?: "local" } {
  const rules = selectorList(values.rules)
  if (rules && values.scope !== undefined) throw new RelayUsage("--rules and --scope both set a preset; pick one")
  const allow = [...(rules ?? []), ...(selectorList(values.allow) ?? [])]
  const scope = rules ? "none" : preset(values.scope)
  const groups = selectorList(values.group)
  const incoming = selectorList(values.in)
  const outgoing = selectorList(values.out)
  return {
    ...(values.name ? { name: values.name as string } : {}),
    ...(values.title !== undefined ? { title: values.title as string } : {}),
    ...(values.under ? { under: values.under as string } : {}),
    ...(scope ? { scope } : {}),
    ...(incoming ? { in: incoming } : {}),
    ...(outgoing ? { out: outgoing } : {}),
    ...(allow.length ? { allow } : {}),
    ...(groups?.length ? { groups } : {}),
    ...(values.ttl !== undefined ? { ttl_s: ttlSeconds(values.ttl as string) } : {}),
    ...(values["no-push"] === true ? { no_push: true } : {}),
    ...peekGrant(values.peek),
  }
}

export function ttlSeconds(text: string): number {
  try {
    return parseSeconds(text, "--ttl")
  } catch (error) {
    throw new RelayUsage(error instanceof Error ? error.message : String(error))
  }
}

const pad = (n: number) => String(n).padStart(2, "0")

/** `HH:MM:SS` in local time */
export function time(iso: string): string {
  const at = new Date(iso)
  return Number.isNaN(at.getTime()) ? iso : `${pad(at.getHours())}:${pad(at.getMinutes())}:${pad(at.getSeconds())}`
}

/** `YYYY-MM-DD HH:MM:SS` in local time */
export function stamp(iso: string): string {
  const at = new Date(iso)
  return Number.isNaN(at.getTime()) ? iso : `${at.getFullYear()}-${pad(at.getMonth() + 1)}-${pad(at.getDate())} ${time(iso)}`
}

/** names the `swarm claude` launcher's pid, so only the Claude Code it started (not a nested or spawned one) takes channel pushes */
export const CHANNELS_ENV = "SCP_CHANNELS"

/** set for a detached spawn's runner: the walk of the shell that ran `swarm spawn`, as JSON */
export const SPAWN_RUNNER = "SCP_SPAWN_RUNNER"

export const CLAUDE_SESSION_ENV = [
  "CLAUDE_BG_SOURCE",
  "CLAUDE_CODE_SESSION_KIND",
  "CLAUDE_CODE_IS_COWORK",
  "CLAUDE_CODE_ENTRYPOINT",
  "CLAUDE_CODE_MESSAGING_SOCKET",
  "CLAUDE_CODE_MESSAGING_TOKEN",
  "CLAUDE_CODE_SESSION_ID",
  "CLAUDE_CODE_WORKSPACE_HOST_PATHS",
]

/** the spawner's own identity, which the harness it starts must not inherit */
const SPAWNER_IDENTITY = [
  ...CLAUDE_SESSION_ENV,
  "SCP_NAME",
  "SCP_SESSION",
  "SCP_GRANT",
  "SCP_PARENT",
  "SCP_UNDER",
  "SCP_HARNESS",
  "SCP_SHIM_BINDING",
  "SCP_HARNESS_PID",
  "SCP_HARNESS_ORIGIN",
  "SCP_ROOT",
  SPAWN_RUNNER,
  "CODEX_INTERNAL_ORIGINATOR_OVERRIDE",
  "SCP_AGY_CONVERSATION_FILE",
  "KIMI_CODE_SESSION_ID",
  "SCP_KIMI_SESSION_FILE",
]

/** the harness's environment: ours without the spawner's identity, plus the grant's variables and --labels */
export function spawnEnvironment(parent: Record<string, string | undefined>, grant: Record<string, string>, labels?: string): Record<string, string> {
  const env: Record<string, string> = {}
  for (const [key, value] of Object.entries(parent)) if (value !== undefined && !SPAWNER_IDENTITY.includes(key)) env[key] = value
  return { ...env, ...grant, ...(labels !== undefined ? { SCP_LABELS: labels } : {}) }
}
