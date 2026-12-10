import { execFile, spawnSync } from "node:child_process"
import {
  closeSync,
  constants,
  existsSync,
  openSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  statSync,
  symlinkSync,
  unlinkSync,
  writeFileSync,
} from "node:fs"
import { basename, join } from "node:path"
import { type BrokerTask, type BrokerTaskContext, connectBroker, privateDir, readOwnedFile, relayDir } from "@scp-dev/broker"
import { CLI_NAME, LIMITS, type LocalAgent, objContextText, type ReviveRecord, reviveRecord } from "@scp-dev/core"
import { BACKGROUNDED, bgDir, CLAUDE_MCP, LAUNCHER_IDENTITY } from "./claude"
import { RelayUsage, terminalAttached } from "./common"
import { goneCommand, mcpMount, mcpWords, mountVars, pinMode } from "./native"
import { configDir } from "./relay"
import { whichOnPath } from "./setup"
import { claudeTranscripts } from "./spawn"
import { note, parseSeconds, printTable, SELF } from "./term"
import { safeCwd } from "./cwd"

type Env = Record<string, string | undefined>

/** the provider a stopped or removed worker is hibernated by; its waker is `swarm claude-wake` */
export const CLAUDE_BG_PROVIDER = "claude-bg"
export const CLAUDE_WAKE_TIMEOUT_S = 90
/** how often the broker looks for workers to stop or remove */
export const CLAUDE_BG_EVERY_MS = 120_000
/** the longest interval a timer holds, 2^31 - 1 ms */
const CLAUDE_BG_EVERY_MAX_S = 2_147_483
const STOP_AFTER_S = 120
const IDLE_AFTER_S = 600
const LIST_TIMEOUT_MS = 15_000
const ACT_TIMEOUT_MS = 30_000
/** a refused `claude rm` is tried again no sooner than this */
const RM_RETRY_MS = 86_400_000
const SHORT_ID = /^[0-9a-f]{8}$/
const SESSION_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/
/** a session name passed back to `claude --name`: never read as an option */
const SAFE_NAME = /^[\w.@+ ][\w.@+ -]{0,99}$/
const WAKE_PROMPT = "You were woken by an SCP message: read it with relay_inbox."
const WAKE_TICKET = /^kwt_[0-9a-f]{64}$/

/**
 * the hibernation ref of a worker this policy stops or removes: its revive record (SPEC section 19.1), so the endpoint shows revivable, or
 * the bare session id when the record would not fit a ref
 */
export function reviveRef(sessionId: string, cwd: string, name: string | undefined): string {
  const record: ReviveRecord = {
    via: CLAUDE_BG_PROVIDER,
    harness: "claude-code",
    session: sessionId,
    cwd,
    argv: ["claude", "--bg", "--resume", sessionId, ...(name && SAFE_NAME.test(name) ? ["--name", name] : [])],
  }
  const text = JSON.stringify(record)
  return text.length <= LIMITS.wakeRefChars ? text : sessionId
}

/** the session id a `claude-bg` hibernation ref names: a revive record's session, or the bare id */
export function refSession(ref: string): string {
  return reviveRecord(ref)?.session ?? ref
}

/** one entry of `claude agents --json [--all]` */
export interface ClaudeEntry {
  id?: string
  cwd?: string
  kind?: string
  sessionId?: string
  name?: string
  state?: string
  pid?: number
  status?: string
}

/**
 * a background session `swarm claude --bg` started: its `<id>.json` MCP config, the handle that config claims, and whether it asked for a
 * parent (a grant or `SCP_UNDER`), which tells a worker from a root once its endpoint is gone
 */
export interface BgRecord {
  file: string
  handle?: string
  parented?: boolean
}

/** what `<id>.state.json` keeps of a worker this policy stopped or removed, so its waker can bring it back */
export interface BgState {
  sessionId: string
  cwd: string
  name?: string
  handle?: string
  stoppedAt?: number
  removedAt?: number
  rmRefused?: { at: number; reason: string }
  /** the short id a wake's resume brought the session back under, when Claude Code gave it a new one */
  movedTo?: string
  /** `swarm claude --bg` saw the session die as it started */
  failed?: { at: number; reason: string }
}

/** when a worker leaves Claude's agents list: as it stops (`on_stop`), once its endpoint is historic (`historic`), or never (false) */
export type RemoveMode = "on_stop" | "historic" | false

/**
 * `stopAfterS`: idle seconds before a finished worker stops; `idleAfterS`: idle seconds before any worker stops, finished or not;
 * `Infinity` never; `remove`: when a worker is removed
 */
export interface BgConfig {
  stopAfterS: number
  idleAfterS: number
  remove: RemoveMode
}

export type AgentFacts = Pick<
  LocalAgent,
  | "id"
  | "address"
  | "handle"
  | "harness"
  | "parent"
  | "children"
  | "subagents"
  | "harness_session"
  | "surface"
  | "state"
  | "presence"
  | "historic"
  | "worked_at"
  | "mail_at"
  | "connections"
  | "hibernate"
  | "unread"
  | "unread_at"
  | "handed_back"
>

/** `record` is absent for a session `swarm claude --bg` did not start: such a session is stopped, never removed */
type Target = { id: string; entry: ClaudeEntry; agent: AgentFacts; record?: BgRecord }
/** a stopped worker `swarm claude --bg` started whose endpoint is gone: nothing can wake it, so it only leaves Claude's list */
type Orphan = { kind: "orphan"; id: string; entry: ClaudeEntry; record: BgRecord; agent?: undefined }
export type Action =
  | ({ kind: "stop" } & Target)
  | ({ kind: "remove"; live: boolean } & Target)
  | ({ kind: "unhibernate" } & Target)
  | Orphan
  | { kind: "keep"; id: string; entry: ClaudeEntry; agent?: AgentFacts; reason: string }

export interface PlanInput {
  entries: ClaudeEntry[]
  agents: AgentFacts[]
  records: Map<string, BgRecord>
  states: Map<string, BgState>
  /** the sessions `claude attach` holds, by id, name or session id */
  attached: Set<string>
  /** the process table, `ps -Ao pid=,ppid=,lstart=,args=`; null when unread, which keeps every live session */
  processes: string | null
  now: number
  config: BgConfig
  /** idle seconds that replace the configured thresholds */
  olderThanS?: number
  stopOnly?: boolean
  /** try a refused `claude rm` again at once */
  retryRefused?: boolean
  /** the session ids of the sessions the caller runs in, never stopped or removed */
  self?: Set<string>
  /** the caller's own process and its ancestors: a session whose process is one of them is never stopped or removed */
  selfPids?: Set<number>
}

/**
 * the endpoint of a session: the one its hooks named with its session id, else the one its record claims, unless that one runs another
 * session; without a record only its session id names it
 */
const keyIndex = new WeakMap<AgentFacts[], { sessions: Map<string, AgentFacts>; handles: Map<string, AgentFacts> }>()

/** the first agent of each harness session and of each handle, indexed once per agents list */
function keysOf(agents: AgentFacts[]): { sessions: Map<string, AgentFacts>; handles: Map<string, AgentFacts> } {
  let index = keyIndex.get(agents)
  if (!index) {
    index = { sessions: new Map(), handles: new Map() }
    for (const agent of agents) {
      if (agent.harness_session !== null && !index.sessions.has(agent.harness_session)) index.sessions.set(agent.harness_session, agent)
      if (!index.handles.has(agent.handle)) index.handles.set(agent.handle, agent)
    }
    keyIndex.set(agents, index)
  }
  return index
}

function endpointOf(entry: ClaudeEntry, record: BgRecord | undefined, agents: AgentFacts[]): AgentFacts | undefined {
  const index = keysOf(agents)
  const bySession = entry.sessionId ? index.sessions.get(entry.sessionId) : undefined
  if (bySession || !record) return bySession
  const byHandle = record.handle === undefined ? undefined : index.handles.get(record.handle)
  return byHandle && (byHandle.harness_session === null || byHandle.harness_session === entry.sessionId) ? byHandle : undefined
}

const attachedTo = (entry: ClaudeEntry, attached: Set<string>): boolean =>
  [entry.id, entry.name, entry.sessionId].some((key) => key !== undefined && attached.has(key))

/**
 * the workers under an endpoint that still run: a local child not historic and online or working, any child the broker's local agents do not
 * list, and its in-process subagents of its current session not done
 */
export function liveChildren(agent: AgentFacts, agents: AgentFacts[]): number {
  const local = childrenOf(agents).get(agent.address) ?? []
  const live = local.filter((one) => !one.historic && (one.presence === "online" || one.state === "working")).length
  return live + Math.max(0, agent.children - local.length) + agent.subagents
}

const childIndex = new WeakMap<AgentFacts[], Map<string, AgentFacts[]>>()

/** the agents by parent address, indexed once per agents list */
function childrenOf(agents: AgentFacts[]): Map<string, AgentFacts[]> {
  let index = childIndex.get(agents)
  if (!index) {
    index = new Map()
    for (const one of agents) {
      if (one.parent === null) continue
      const siblings = index.get(one.parent)
      if (siblings) siblings.push(one)
      else index.set(one.parent, [one])
    }
    childIndex.set(agents, index)
  }
  return index
}

/** a session in a worktree Claude Code made for it (`claude -w`): `claude rm` deletes that worktree when clean, so a wake could not resume it */
const claudeWorktree = (cwd: string | undefined): boolean => cwd?.includes("/.claude/worktrees/") === true
/** `on_stop` waits for historic for a session `claude rm` would take its worktree from */
const removeModeOf = (config: BgConfig, cwd: string | undefined): RemoveMode =>
  config.remove === "on_stop" && claudeWorktree(cwd) ? "historic" : config.remove
const finishedOf = (agent: AgentFacts): boolean => agent.state === "done" || agent.handed_back
/** the idle seconds before the policy stops a session */
const stopAfter = (agent: AgentFacts, config: BgConfig): number => (finishedOf(agent) ? Math.min(config.stopAfterS, config.idleAfterS) : config.idleAfterS)

/** a refused `claude rm` of the session is held: tried again only after a day, or at once with `retryRefused` */
function refusal(input: PlanInput, id: string): BgState["rmRefused"] | undefined {
  const refused = input.states.get(id)?.rmRefused
  return refused !== undefined && !input.retryRefused && input.now - refused.at < RM_RETRY_MS ? refused : undefined
}

const ownSession = (input: PlanInput, entry: ClaudeEntry, agent?: AgentFacts): boolean =>
  [entry.sessionId, agent?.harness_session].some((key) => typeof key === "string" && input.self?.has(key)) ||
  (typeof entry.pid === "number" && input.selfPids?.has(entry.pid) === true)

/** why a session `swarm claude --bg` started, whose endpoint is gone, stays in Claude's list; null when it leaves it */
function orphanKept(input: PlanInput, entry: ClaudeEntry, record: BgRecord): string | null {
  if (typeof entry.pid === "number") return "no endpoint"
  if (!record.parented) return "no endpoint, and it started as a root"
  if (input.stopOnly || input.config.remove === false) return "no endpoint"
  if (attachedTo(entry, input.attached)) return "attached"
  if (ownSession(input, entry)) return "the caller's own session"
  const refused = refusal(input, entry.id!)
  return refused ? `claude rm refused: ${refused.reason}` : null
}

/**
 * what to do with each background session: only a worker, an endpoint linked under a parent, with no live workers, no
 * `claude attach` and not the caller's own is ever stopped, and only while Claude shows it exactly idle. Such a worker stops after
 * `idleAfterS` without work, a finished one (done or handed back) after `stopAfterS` when sooner. A worker `swarm claude --bg` started
 * is removed as it stops (`on_stop`), or once its endpoint is historic (`historic`); a stopped one whose endpoint is gone and that
 * asked for a parent is removed too, since nothing could wake it. `olderThanS` replaces the thresholds
 */
export function plan(input: PlanInput): Action[] {
  const actions: Action[] = []
  for (const entry of input.entries) {
    const id = entry.id
    if (entry.kind !== "background" || typeof id !== "string" || !SHORT_ID.test(id)) continue
    const keep = (reason: string, agent?: AgentFacts) => actions.push({ kind: "keep", id, entry, ...(agent ? { agent } : {}), reason })
    const record = input.records.get(id)
    const agent = endpointOf(entry, record, input.agents)
    if (!agent) {
      const kept = record ? orphanKept(input, entry, record) : "no SCP endpoint, so nothing could wake it"
      if (kept === null) actions.push({ kind: "orphan", id, entry, record: record! })
      else keep(kept)
      continue
    }
    const live = typeof entry.pid === "number"
    if (live && agent.hibernate === CLAUDE_BG_PROVIDER && agent.connections > 0)
      actions.push({ kind: "unhibernate", id, entry, agent, ...(record ? { record } : {}) })
    if (!record) {
      keep(`not started by ${CLI_NAME} claude --bg, so no wake ticket would take its endpoint back`, agent)
      continue
    }
    if (!agent.parent) {
      keep("a root", agent)
      continue
    }
    const running = liveChildren(agent, input.agents)
    if (running > 0) {
      keep(`${running} live worker${running === 1 ? "" : "s"}`, agent)
      continue
    }
    if (attachedTo(entry, input.attached)) {
      keep("attached", agent)
      continue
    }
    if (ownSession(input, entry, agent)) {
      keep("the caller's own session", agent)
      continue
    }
    const polling = live && input.processes !== null && onlyPollsInbox(input.processes, entry.pid!)
    const waits = polling && entry.status === "busy" && onlyPollsInbox(input.processes!, entry.pid!, Date.parse(agent.worked_at))
    if (live && entry.status !== "idle" && !waits) {
      keep(entry.status ?? "busy", agent)
      continue
    }
    const commands = live ? commandsOf(input.processes, entry.pid!) : null
    if (commands) {
      keep(commands, agent)
      continue
    }
    if (polling && agent.unread) {
      keep("polling its inbox, which has unread mail", agent)
      continue
    }
    const idleMs = input.now - Date.parse(agent.worked_at)
    const older = input.olderThanS
    const refused = refusal(input, id)
    const threshold = older ?? stopAfter(agent, input.config)
    const due = !live || idleMs >= threshold * 1000
    const mode = removeModeOf(input.config, entry.cwd)
    const removable = older !== undefined ? idleMs >= older * 1000 : mode === "on_stop" ? due : mode === "historic" && agent.historic && due
    if (!input.stopOnly && !refused && removable) {
      actions.push({ kind: "remove", id, entry, agent, record, live })
      continue
    }
    if (!live) {
      const waits = !input.stopOnly && input.config.remove === "on_stop" && mode === "historic"
      keep(refused ? `claude rm refused: ${refused.reason}` : waits ? "in a claude worktree until historic" : "stopped", agent)
      continue
    }
    if (!Number.isFinite(threshold)) {
      keep(finishedOf(agent) ? "stop_after_s and idle_after_s are Infinity" : "not done, and idle_after_s is Infinity", agent)
      continue
    }
    if (!(idleMs >= threshold * 1000)) {
      keep(`${polling ? "polling its inbox, " : ""}idle ${Math.max(0, Math.floor(idleMs / 1000))} s of ${threshold} s`, agent)
      continue
    }
    actions.push({ kind: "stop", id, entry, agent, ...(record ? { record } : {}) })
  }
  return actions
}

/** idle seconds: a number, a duration such as 30m, or Infinity; undefined when unreadable */
function seconds(value: unknown): number | undefined {
  if (value === Number.POSITIVE_INFINITY || value === "Infinity") return Number.POSITIVE_INFINITY
  if (typeof value === "number") return Number.isFinite(value) && value >= 0 ? value : undefined
  if (typeof value !== "string") return undefined
  if (/^\d+(\.\d+)?$/.test(value.trim())) return Number(value.trim())
  try {
    return parseSeconds(value, "stop_after_s")
  } catch {
    return undefined
  }
}

/** `on_stop` (also true or 1), `historic`, or false (also 0); undefined when unreadable */
function removeMode(value: unknown): RemoveMode | undefined {
  if (value === true || value === "1" || value === "true" || value === "on_stop") return "on_stop"
  if (value === "historic") return "historic"
  if (value === false || value === "0" || value === "false") return false
  return undefined
}

function configFile(env: Env): Record<string, unknown> {
  try {
    const parsed = JSON.parse(readOwnedFile(join(configDir(env), "config.json"))) as unknown
    return parsed && typeof parsed === "object" ? (parsed as Record<string, unknown>) : {}
  } catch {
    return {}
  }
}

const section = (file: Record<string, unknown>, key: string): Record<string, unknown> => {
  const value = file[key]
  return value && typeof value === "object" ? (value as Record<string, unknown>) : {}
}

/** `$<own>`, else `<section>.idle_after_s`, else the shared `$SCP_IDLE_AFTER_S`, else `lifecycle.idle_after_s`; undefined when none is set */
function idleSetting(env: Env, file: Record<string, unknown>, own: string, key: string): number | undefined {
  return seconds(env[own]) ?? seconds(section(file, key).idle_after_s) ?? seconds(env.SCP_IDLE_AFTER_S) ?? seconds(section(file, "lifecycle").idle_after_s)
}

/** how long a Claude Code background worker may idle: `$SCP_CLAUDE_BG_IDLE_AFTER_S`, else `claude_bg.idle_after_s`, else the shared default, else 600 s */
export const idleAfterS = (env: Env): number => bgConfig(env).idleAfterS

/** how long a spawn holds a resumable worker: `$SCP_SPAWN_IDLE_AFTER_S`, else `spawn.idle_after_s`, else the shared default; undefined when none is set */
export const spawnIdleAfterS = (env: Env): number | undefined => idleSetting(env, configFile(env), "SCP_SPAWN_IDLE_AFTER_S", "spawn")

/**
 * `$SCP_CLAUDE_BG_STOP_AFTER_S` and `$SCP_CLAUDE_BG_REMOVE`, else `claude_bg.stop_after_s` and `claude_bg.remove` in config.json, else 120 s
 * and `on_stop`; the idle time as `idleAfterS` says
 */
export function bgConfig(env: Env): BgConfig {
  const file = configFile(env)
  const bg = section(file, "claude_bg")
  return {
    stopAfterS: seconds(env.SCP_CLAUDE_BG_STOP_AFTER_S) ?? seconds(bg.stop_after_s) ?? STOP_AFTER_S,
    idleAfterS: idleSetting(env, file, "SCP_CLAUDE_BG_IDLE_AFTER_S", "claude_bg") ?? IDLE_AFTER_S,
    remove: removeMode(env.SCP_CLAUDE_BG_REMOVE) ?? removeMode(bg.remove) ?? "on_stop",
  }
}

/**
 * `$SCP_HISTORIC_AFTER_S`, else `historic_after_s` (alias `lifecycle.historic_after_s`) in config.json: seconds, a duration such as 2h, or
 * Infinity; undefined (and 0) leaves the broker's default
 */
export function historicAfterS(env: Env): number | undefined {
  const file = configFile(env)
  const value = seconds(env.SCP_HISTORIC_AFTER_S) ?? seconds(file.historic_after_s) ?? seconds(section(file, "lifecycle").historic_after_s)
  return value === 0 ? undefined : value
}

/** a parsed file, kept while its inode, size and modification time stay the same */
type Cached<T> = { ino: number; size: number; mtimeMs: number; value: T }

/** `parse` of the file at `path`, read again only once the file changed; a broker task rereads the same files every run */
function cachedRead<T>(cache: Map<string, Cached<T>>, path: string, parse: (path: string) => T): T {
  const stat = statSync(path)
  const hit = cache.get(path)
  if (hit && hit.ino === stat.ino && hit.size === stat.size && hit.mtimeMs === stat.mtimeMs) return hit.value
  const value = parse(path)
  if (cache.size > 16_384) cache.clear()
  cache.set(path, { ino: stat.ino, size: stat.size, mtimeMs: stat.mtimeMs, value })
  return value
}

const recordCache = new Map<string, Cached<BgRecord>>()
const stateCache = new Map<string, Cached<BgState | undefined>>()

/** the sessions `swarm claude --bg` started, by short id */
export function readRecords(env: Env): Map<string, BgRecord> {
  const dir = bgDir(env)
  const records = new Map<string, BgRecord>()
  let names: string[] = []
  try {
    names = readdirSync(dir)
  } catch {
    return records
  }
  for (const name of names) {
    const id = name.slice(0, -".json".length)
    if (!name.endsWith(".json") || !SHORT_ID.test(id)) continue
    try {
      const record = cachedRead(recordCache, join(dir, name), (path) => {
        const file = realpathSync(path)
        const config = JSON.parse(readFileSync(file, "utf8")) as { mcpServers?: { scp?: { env?: Record<string, unknown> } } }
        const vars = config.mcpServers?.scp?.env ?? {}
        const handle = vars.SCP_NAME
        const parented = [vars.SCP_GRANT, vars.SCP_UNDER].some((value) => typeof value === "string" && value !== "")
        return { file, ...(typeof handle === "string" && handle ? { handle } : {}), ...(parented ? { parented } : {}) }
      })
      records.set(id, record)
    } catch {}
  }
  return records
}

const statePath = (env: Env, id: string) => join(bgDir(env), `${id}.state.json`)

export function readState(env: Env, id: string): BgState | undefined {
  try {
    return cachedRead(stateCache, statePath(env, id), (path) => {
      const state = JSON.parse(readFileSync(path, "utf8")) as BgState
      return typeof state?.sessionId === "string" && typeof state.cwd === "string" ? state : undefined
    })
  } catch {
    return undefined
  }
}

/** every background session a state file records, by short id */
export function readAllStates(env: Env): (BgState & { id: string })[] {
  let names: string[] = []
  try {
    names = readdirSync(bgDir(env))
  } catch {
    return []
  }
  return names.flatMap((name) => {
    const id = name.slice(0, -".state.json".length)
    const state = name.endsWith(".state.json") && SHORT_ID.test(id) ? readState(env, id) : undefined
    return state ? [{ ...state, id }] : []
  })
}

/** `text` at `path`, mode 0600, by rename from a temporary file of this writer alone, so two writers never share one */
function writePrivate(path: string, text: string): void {
  const temp = `${path}.${process.pid}.${crypto.randomUUID()}.tmp`
  const fd = openSync(temp, "wx", 0o600)
  try {
    try {
      writeFileSync(fd, text)
    } finally {
      closeSync(fd)
    }
    renameSync(temp, path)
  } catch (error) {
    try {
      unlinkSync(temp)
    } catch {}
    throw error
  }
}

export function writeState(env: Env, id: string, state: BgState): void {
  privateDir(bgDir(env))
  writePrivate(statePath(env, id), `${JSON.stringify(state, null, 2)}\n`)
}

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0)
    return true
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "EPERM"
  }
}

/** `ps`, by its path where it has one, so a `ps` on PATH never decides a lock */
const PS = existsSync("/bin/ps") ? "/bin/ps" : "ps"

/** what `ps -o <field>= -p <pid>` prints of process `pid` in the C locale and UTC, trimmed; undefined when `ps` cannot tell */
function psField(pid: number, field: "lstart" | "stat"): string | undefined {
  const run = spawnSync(PS, ["-o", `${field}=`, "-p", String(pid)], {
    encoding: "utf8",
    env: { ...process.env, LC_ALL: "C", TZ: "UTC" },
    stdio: ["ignore", "pipe", "ignore"],
    timeout: 10_000,
  })
  const text = run.status === 0 ? run.stdout.trim() : ""
  return text === "" ? undefined : text
}

/** when process `pid` started, as `ps` prints it in the C locale and UTC; undefined when `ps` cannot tell */
const startedAt = (pid: number): string | undefined => psField(pid, "lstart")

let ownStart: string | undefined | null = null

/** this process's holder record: its pid and, when `ps` can tell, when it started, so a later process with the same pid is told apart */
function ownHolder(): string {
  if (ownStart === null) ownStart = startedAt(process.pid)
  return `${JSON.stringify({ pid: process.pid, ...(ownStart !== undefined ? { started: ownStart } : {}) })}\n`
}

/**
 * whether the holder file `name` in `dir` still claims its session: gone, stale (its process is verifiably gone: no such pid, a zombie, or
 * that pid started at another time) or held. Age never makes a holder stale, and one that cannot be told is held
 */
function holder(dir: string, name: string, prefix: string): "gone" | "stale" | "held" {
  let text: string
  try {
    text = readFileSync(join(dir, name), { encoding: "utf8", flag: constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK })
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "ENOENT" ? "gone" : "held"
  }
  let record: { pid?: unknown; started?: unknown } | null | undefined
  try {
    record = JSON.parse(text) as { pid?: unknown; started?: unknown } | null
  } catch {
    record = undefined
  }
  const named = Number(name.slice(prefix.length).split(".")[0])
  const pid = typeof record?.pid === "number" ? record.pid : named
  if (!Number.isInteger(pid) || pid <= 0) return "held"
  if (!alive(pid) || psField(pid, "stat")?.startsWith("Z")) return "stale"
  const started = typeof record?.started === "string" ? record.started : undefined
  const now = started === undefined ? undefined : startedAt(pid)
  return now !== undefined && now !== started ? "stale" : "held"
}

/**
 * the lock of session `id`, held while a run acts on that session, so a task and a `claude prune` at once never both stop or remove it.
 * Each run publishes a holder file of its own, `<id>.lock.<pid>.<random>`, then holds the session only when no other live holder file is
 * there; one published before its listing is always seen, so two runs never both hold it, and both may back off. A run deletes its own
 * file and the files of holders whose process is verifiably gone, never another live one. Returns what releases it, or undefined while
 * another run holds it
 */
export function lockSession(env: Env, id: string): (() => void) | undefined {
  const dir = privateDir(bgDir(env))
  const prefix = `${id}.lock.`
  const name = `${prefix}${process.pid}.${crypto.randomUUID()}`
  const path = join(dir, name)
  const temp = join(dir, `.${name}.tmp`)
  try {
    writeFileSync(temp, ownHolder(), { flag: "wx", mode: 0o600 })
    renameSync(temp, path)
  } catch (error) {
    try {
      unlinkSync(temp)
    } catch {}
    throw error
  }
  const release = () => {
    try {
      unlinkSync(path)
    } catch {}
  }
  try {
    let held = true
    for (const other of readdirSync(dir)) {
      if (other === name || !other.startsWith(prefix)) continue
      const seen = holder(dir, other, prefix)
      if (seen === "held") held = false
      else if (seen === "stale") {
        try {
          unlinkSync(join(dir, other))
        } catch {}
      }
    }
    if (held) return release
  } catch (error) {
    release()
    throw error
  }
  release()
  return undefined
}

/** the short ids whose state files a plan reads: the recorded sessions and every listed background session */
const stateIds = (records: Map<string, BgRecord>, entries: ClaudeEntry[]): Set<string> =>
  new Set([...records.keys(), ...entries.flatMap((entry) => (entry.id && SHORT_ID.test(entry.id) ? [entry.id] : []))])

function readStates(env: Env, ids: Iterable<string>): Map<string, BgState> {
  const states = new Map<string, BgState>()
  for (const id of ids) {
    const state = readState(env, id)
    if (state) states.set(id, state)
  }
  return states
}

export type Exec = (bin: string, args: string[], options: { timeoutMs: number; env: Env; cwd?: string }) => Promise<{ code: number | null; out: string }>

/** runs `bin` with `args`, never through a shell */
const execRun: Exec = (bin, args, options) =>
  new Promise((done) => {
    execFile(
      bin,
      args,
      { timeout: options.timeoutMs, maxBuffer: 4 << 20, encoding: "utf8", env: options.env, ...(options.cwd ? { cwd: options.cwd } : {}) },
      (error, stdout, stderr) => done({ code: error ? (typeof error.code === "number" ? error.code : null) : 0, out: `${stdout ?? ""}${stderr ?? ""}` }),
    )
  })

/** the environment claude runs with: the caller's, without a launcher's identity or a wake request */
function claudeEnv(env: Env): Env {
  return Object.fromEntries(Object.entries(env).filter(([key]) => !LAUNCHER_IDENTITY.includes(key) && !key.startsWith("SCP_WAKE_")))
}

const firstLine = (text: string): string =>
  text
    .trim()
    .split("\n")[0]!
    .replace(/[\u0000-\u001f\u007f]/g, "")
    .slice(0, 200)

export interface ClaudeBgDeps {
  exec?: Exec
  /** the process table, `ps -Ao pid=,ppid=,lstart=,args=`; null when it cannot be read */
  ps?: () => Promise<string | null>
  /** this process and its ancestors; null when the process table cannot be read */
  ancestors?: () => Promise<Set<number> | null>
  now?: () => number
  log?: (line: string) => void
  /** the decision context of the item a wake is about (`obj_context`); by default read from the broker as an observer */
  objContext?: (item: string) => Promise<unknown>
}

type Claude = { bin: string; env: Env; exec: Exec }

const WAKE_CONTEXT_MS = 5_000

/** reads an item's decision context from the broker as an observer, which reads every space and writes nothing; the connection closes by the deadline */
async function brokerObjContext(env: Env, item: string): Promise<unknown> {
  const client = await connectBroker(relayDir(env as NodeJS.ProcessEnv), undefined, WAKE_CONTEXT_MS)
  const timer = setTimeout(() => client.close(), WAKE_CONTEXT_MS)
  try {
    await client.hello({ observe: true })
    return await client.request("obj_context", { item })
  } finally {
    clearTimeout(timer)
    client.close()
  }
}

/**
 * the prompt a woken lane resumes with: for a wake about an objectives item (its thread `obj:<item>`), the item's context, its question
 * and its last hand-back come with it, so the lane starts from the item; without one, or when the broker cannot say, the plain wake prompt
 */
export async function wakePrompt(env: Env, deps: ClaudeBgDeps = {}): Promise<string> {
  const thread = env.SCP_WAKE_THREAD ?? ""
  if (!thread.startsWith("obj:") || thread.length <= 4) return WAKE_PROMPT
  const item = thread.slice(4)
  try {
    const context = await (deps.objContext ?? ((id: string) => brokerObjContext(env, id)))(item)
    return `${WAKE_PROMPT} The wake is about this item, as it stands:\n\n${objContextText(context)}`
  } catch {
    return WAKE_PROMPT
  }
}

function claudeOf(env: Env, deps: ClaudeBgDeps): Claude | undefined {
  const bin = whichOnPath("claude", env)
  return bin ? { bin, env: claudeEnv(env), exec: deps.exec ?? execRun } : undefined
}

/** `claude agents --json [--all]`; null when it failed */
async function listEntries(claude: Claude, all: boolean): Promise<ClaudeEntry[] | null> {
  const run = await claude.exec(claude.bin, ["agents", "--json", ...(all ? ["--all"] : [])], { timeoutMs: LIST_TIMEOUT_MS, env: claude.env })
  if (run.code !== 0) return null
  try {
    const listed = JSON.parse(run.out) as unknown
    return Array.isArray(listed) ? (listed.filter((entry) => entry && typeof entry === "object") as ClaudeEntry[]) : null
  } catch {
    return null
  }
}

/** the targets of `claude attach <target>` in the process table: an `attach` after a word with `claude` in its path */
export function attachTargets(table: string): Set<string> {
  const targets = new Set<string>()
  for (const line of table.split("\n")) {
    const words = line.trim().split(/\s+/)
    const at = words.indexOf("attach")
    if (at > 0 && words[at + 1] && words.slice(0, at).some((word) => word.split("/").some((part) => part.includes("claude")))) targets.add(words[at + 1]!)
  }
  return targets
}

/** `pid` and its ancestors in a `ps -Ao pid=,ppid=` table */
export function ancestorsOf(table: string, pid: number): Set<number> {
  const parents = new Map<number, number>()
  for (const line of table.split("\n")) {
    const [child, parent] = line.trim().split(/\s+/).map(Number)
    if (Number.isInteger(child) && Number.isInteger(parent)) parents.set(child!, parent!)
  }
  const chain = new Set<number>()
  for (let at: number | undefined = pid; at !== undefined && at > 1 && !chain.has(at); at = parents.get(at)) chain.add(at)
  return chain
}

/** a Bash tool shell of Claude Code: it sources a shell snapshot, or without one ends by writing its cwd, and lives until its command exits */
const BASH_TOOL_SHELL = /\/shell-snapshots\/snapshot-| && pwd -P >\| \S*\/claude-[0-9a-f]+-cwd$/
const SHELLS = new Set(["sh", "bash", "zsh", "dash"])
/** the commands an inbox poll loop may run besides the inbox wait itself, and the filters it may run only on a pipe */
const POLL_WORDS = new Set("while until do done if then else elif fi true false : break continue exit echo printf test [ [[ sleep seq".split(" "))
/** the filters a poll loop may pipe into, each with the operands it takes besides files: a pattern, a jq filter, two sets */
const PIPE_WORDS = new Map(Object.entries({ grep: 1, jq: 1, tr: 2, head: 0, tail: 0, wc: 0, cut: 0 }))
type Proc = { pid: number; args: string; started?: number }
/** a `ps` row: pid, ppid, then optionally its C locale `lstart`, then its arguments */
const PS_ROW = /^\s*(\d+)\s+(\d+)\s+(?:([A-Z][a-z]{2} [A-Z][a-z]{2} +\d{1,2} \d{2}:\d{2}:\d{2} \d{4})\s+)?(.*)$/
/** the file tests of `test`, `[` and `[[`: a loop on one watches the filesystem, not mail */
const FILE_TEST = /^-([a-hkprstuwxGLNOS]|nt|ot|ef)$/

const base = (word: string | undefined): string => word?.replace(/^\\/, "").split("/").at(-1) ?? ""
/** `swarm inbox ... --wait`, also through node or bun and the CLI's `cli.js`, or under `timeout <duration>` */
function inboxWait(words: string[]): boolean {
  const from = base(words[0]) === "timeout" ? 2 : 0
  const at = from + (["node", "bun"].includes(base(words[from])) ? 1 : 0)
  const cli = base(words[at])
  return (cli === CLI_NAME || cli === "cli.js") && words[at + 1] === "inbox" && words.slice(at + 2).some((word) => /^--wait(=|$)/.test(word))
}

/**
 * whether a Bash tool command polls the inbox and does nothing else: each simple command in the text it evaluates is an inbox wait, a
 * shell keyword, test, echo or sleep, or a text filter on a pipe with no file operand. Anything else, a script, a file read or a `gh` call,
 * watches more than mail
 */
export function pollsInbox(args: string): boolean {
  const quoted = /\beval '((?:[^']|'"'"')*)'/.exec(args)
  const raw = quoted ? quoted[1]!.replaceAll(`'"'"'`, "'") : args
  if (/(^|[^<])<\s*(?!\/dev\/null\b)[^\s<(]/.test(raw)) return false
  const text = raw.replace(/\d*[<>]+[|&]?\s*[^\s;&|()<>]*/g, " ")
  const parts = text.split(/(\|\||&&|\$\(|[;|&\n()`{}])/)
  let waits = 0
  for (let at = 0; at < parts.length; at += 2) {
    const words = parts[at]!.match(/(?:[^\s"']+|"[^"]*"|'[^']*')+/g) ?? []
    while (words.length && (/^[A-Za-z_]\w*=/.test(words[0]!) || ["do", "then", "else", "elif", "while", "until", "if", "!"].includes(words[0]!))) words.shift()
    if (!words.length || words[0] === "for") continue
    if (inboxWait(words)) waits++
    else if (PIPE_WORDS.has(words[0]!)) {
      if (parts[at - 1] !== "|" || words.slice(1).filter((word) => !/^-|^\d+$/.test(word)).length > PIPE_WORDS.get(words[0]!)!) return false
    } else if (!POLL_WORDS.has(words[0]!)) return false
    else if (["test", "[", "[["].includes(words[0]!) && words.some((word) => FILE_TEST.test(word))) return false
  }
  return waits > 0
}

/** the Bash tool shells under `pid` in a `ps -Ao pid=,ppid=,lstart=,args=` table, each with the processes under it */
function commandShells(table: string, pid: number): { shell: Proc; under: Proc[] }[] {
  const children = new Map<number, Proc[]>()
  for (const line of table.split("\n")) {
    const row = PS_ROW.exec(line)
    if (!row) continue
    const parent = Number(row[2])
    const started = row[3] ? Date.parse(row[3]) : Number.NaN
    children.set(parent, [...(children.get(parent) ?? []), { pid: Number(row[1]), args: row[4]!, ...(Number.isNaN(started) ? {} : { started }) }])
  }
  const below = (root: number): Proc[] => {
    const found: Proc[] = []
    const queue = [root]
    const seen = new Set(queue)
    while (queue.length)
      for (const child of children.get(queue.pop()!) ?? []) {
        if (seen.has(child.pid)) continue
        seen.add(child.pid)
        found.push(child)
        queue.push(child.pid)
      }
    return found
  }
  const shells: { shell: Proc; under: Proc[] }[] = []
  const queue = [pid]
  const seen = new Set(queue)
  while (queue.length)
    for (const child of children.get(queue.pop()!) ?? []) {
      if (seen.has(child.pid)) continue
      seen.add(child.pid)
      if (BASH_TOOL_SHELL.test(child.args)) shells.push({ shell: child, under: below(child.pid) })
      else queue.push(child.pid)
    }
  return shells
}

/**
 * whether a command Claude Code's Bash tool started still runs under `pid` in a `ps -Ao pid=,ppid=,lstart=,args=` table: a descendant shell that
 * sources a shell snapshot. MCP servers, hooks and other helpers do not count
 */
export function runsCommand(table: string, pid: number): boolean {
  return commandShells(table, pid).length > 0
}

/**
 * whether every command running under `pid` is an inbox poll loop ({@link pollsInbox}) that waits on the inbox right now: under its shell
 * runs a `swarm inbox --wait` and nothing but that and subshells of the same command. False with no command at all. With `after`, one of
 * them also started at or after it: a loop the turn started after the session's last hook, so the turn waits on it rather than on a model
 * that runs beside a `run_in_background` loop, whose launch fires a hook after the loop starts
 */
export function onlyPollsInbox(table: string, pid: number, after?: number): boolean {
  const shells = commandShells(table, pid)
  return (
    shells.length > 0 &&
    (after === undefined || shells.some(({ shell }) => shell.started !== undefined && shell.started >= after)) &&
    shells.every(
      ({ shell, under }) =>
        pollsInbox(shell.args) &&
        under.some((one) => inboxWait(one.args.trim().split(/\s+/))) &&
        under.every((one) => inboxWait(one.args.trim().split(/\s+/)) || (SHELLS.has(base(one.args.split(/\s+/)[0])) && one.args === shell.args)),
    )
  )
}

/** why the process tree keeps a live session: a command still runs under it, or the table is unread; null also while it only polls its inbox */
const commandsOf = (table: string | null, pid: number): string | null =>
  table === null ? "ps failed, so running commands are unknown" : runsCommand(table, pid) && !onlyPollsInbox(table, pid) ? "running a background command" : null

const psAncestors = (env: Env, exec: Exec) => async (): Promise<Set<number> | null> => {
  const run = await exec("ps", ["-Ao", "pid=,ppid="], { timeoutMs: LIST_TIMEOUT_MS, env })
  return run.code === 0 ? ancestorsOf(run.out, process.pid) : null
}

const psTable = (env: Env, exec: Exec) => async (): Promise<string | null> => {
  const run = await exec("ps", ["-Ao", "pid=,ppid=,lstart=,args="], { timeoutMs: LIST_TIMEOUT_MS, env: { ...env, LC_ALL: "C" } })
  return run.code === 0 ? run.out : null
}

/** how the policy acts on the broker: in the broker's own task, or over its socket as the human */
export interface BgPort {
  agents(): Promise<AgentFacts[]>
  hibernate(agent: AgentFacts, ref: string): Promise<void>
  unhibernate(agent: AgentFacts): Promise<void>
  /** the waker runs at once when a message is due */
  kick(agent: AgentFacts, ref: string): Promise<void>
}

export function taskPort(context: BrokerTaskContext): BgPort {
  return {
    agents: async () => context.agents(),
    hibernate: async (agent, ref) => context.hibernate(agent.id, CLAUDE_BG_PROVIDER, ref),
    unhibernate: async (agent) => context.unhibernate(agent.id),
    kick: async (agent, ref) => context.hibernate(agent.id, CLAUDE_BG_PROVIDER, ref),
  }
}

type Act = Exclude<Action, { kind: "keep" }>
export type Outcome = { action: Act; ok: boolean; note: string }

const later = (now: string | null | undefined, then: string | null): boolean => !!now && (then === null || Date.parse(now) > Date.parse(then))
/** the session got mail or did work since `then` (unread mail it already had is no change), gained live workers, lost its parent, or is gone */
function changed(agents: AgentFacts[], then: AgentFacts): boolean {
  const now = agents.find((one) => one.id === then.id)
  return (
    !now ||
    (now.unread && !then.unread) ||
    later(now.worked_at, then.worked_at) ||
    later(now.mail_at, then.mail_at) ||
    (then.parent !== null && !now.parent) ||
    liveChildren(now, agents) > 0
  )
}

async function current(port: BgPort, agent: AgentFacts): Promise<AgentFacts | undefined> {
  return (await port.agents()).find((one) => one.id === agent.id)
}

type Run = { claude: Claude; env: Env; now: () => number; ps: () => Promise<string | null> }

const runOf = (claude: Claude, env: Env, now: () => number, ps: () => Promise<string | null>): Run => ({ claude, env, now, ps })

/**
 * why the planned worker may no longer be stopped or removed: it changed since the plan, a `claude attach` holds it now, or a command
 * still runs under its process
 */
async function moved(target: Target, port: BgPort, run: Run): Promise<string | null> {
  const agents = await port.agents()
  if (changed(agents, target.agent)) return "it got work"
  const table = await run.ps()
  if (table === null) return "ps failed, so attached sessions are unknown"
  if (attachedTo(target.entry, attachTargets(table))) return "attached"
  if (typeof target.entry.pid !== "number") return null
  if (onlyPollsInbox(table, target.entry.pid) && agents.find((one) => one.id === target.agent.id)?.unread) return "polling its inbox, which has unread mail"
  return commandsOf(table, target.entry.pid)
}

/**
 * hibernates the worker, checks nothing reached it, stops it, then brings it back at once when a message raced in: through its waker while
 * that message is unread, else by respawning it awake, since its shim may have handed the message to the session just before the stop.
 * Unread mail it already had at the plan never brings it back
 */
async function stopWorker(target: Target, port: BgPort, run: Run): Promise<string | null> {
  const { id, entry, agent } = target
  const { claude } = run
  const sessionId = entry.sessionId
  if (!sessionId || !SESSION_ID.test(sessionId) || !entry.cwd) return "no session id or cwd"
  const ref = reviveRef(sessionId, entry.cwd, entry.name)
  const previous = readState(run.env, id)
  const restore = () => {
    if (previous) writeState(run.env, id, previous)
    else unlinkSync(statePath(run.env, id))
  }
  writeState(run.env, id, { sessionId, cwd: entry.cwd, ...(entry.name ? { name: entry.name } : {}), handle: agent.handle })
  await port.hibernate(agent, ref)
  const why = (await moved(target, port, run)) ?? (await stillIdle(claude, target, run))
  if (why) {
    await port.unhibernate(agent)
    restore()
    return why
  }
  const stopped = await claude.exec(claude.bin, ["stop", id], { timeoutMs: ACT_TIMEOUT_MS, env: claude.env })
  if (stopped.code !== 0) {
    await port.unhibernate(agent)
    restore()
    return `claude stop failed: ${firstLine(stopped.out) || `exit ${stopped.code}`}`
  }
  writeState(run.env, id, { sessionId, cwd: entry.cwd, ...(entry.name ? { name: entry.name } : {}), handle: agent.handle, stoppedAt: run.now() })
  const after = await current(port, agent)
  if (!after) return null
  if (later(after.unread_at, agent.mail_at)) {
    await port.kick(agent, ref)
    return "mail raced the stop, so its waker brings it back"
  }
  if (!later(after.mail_at, agent.mail_at)) {
    if (after.hibernate !== CLAUDE_BG_PROVIDER) await port.hibernate(agent, ref)
    return null
  }
  await port.unhibernate(agent)
  if (target.record) armTicket(target.record.file, undefined, run.env)
  const respawned = await claude.exec(claude.bin, ["respawn", id], { timeoutMs: ACT_TIMEOUT_MS, env: claude.env })
  if (respawned.code === 0) return "mail raced the stop, so it was respawned"
  await port.hibernate(agent, ref)
  return `mail raced the stop and claude respawn failed: ${firstLine(respawned.out) || `exit ${respawned.code}`}`
}

/**
 * null while `claude agents` still shows the session idle with the planned pid, or busy only polling its inbox by a process table read
 * after it, right before `claude stop`; a turn that starts in the moment between these reads and the stop is not caught
 */
async function stillIdle(claude: Claude, { id, entry, agent }: Target, run: Run): Promise<string | null> {
  const listed = (await listEntries(claude, true))?.find((one) => one.id === id)
  if (!listed || listed.pid !== entry.pid || typeof entry.pid !== "number") return `claude shows it ${listed ? (listed.status ?? "busy") : "unlisted"}`
  if (listed.status === "idle") return null
  if (listed.status !== "busy") return `claude shows it ${listed.status ?? "busy"}`
  const table = await run.ps()
  return table !== null && onlyPollsInbox(table, entry.pid, Date.parse(agent.worked_at)) ? null : "claude shows it busy"
}

/** null while `claude agents` lists the session with no process, read right before `claude rm` */
async function stillStopped(claude: Claude, id: string): Promise<string | null> {
  const listed = (await listEntries(claude, true))?.find((one) => one.id === id)
  if (!listed) return "claude agents failed or no longer lists it"
  return typeof listed.pid === "number" ? `claude shows it running again (${listed.status ?? "busy"})` : null
}

async function removeWorker(target: Target & { live: boolean }, port: BgPort, run: Run): Promise<string | null> {
  const { id, entry, agent } = target
  const { claude, env, now } = run
  const sessionId = entry.sessionId
  if (!sessionId || !SESSION_ID.test(sessionId) || !entry.cwd) return "no session id or cwd"
  const ref = reviveRef(sessionId, entry.cwd, entry.name)
  if (target.live) {
    const failed = await stopWorker(target, port, run)
    if (failed) return failed
  } else {
    const previous = readState(env, id)
    writeState(env, id, { ...previous, sessionId, cwd: entry.cwd, ...(entry.name ? { name: entry.name } : {}), handle: agent.handle })
    if (agent.hibernate !== CLAUDE_BG_PROVIDER) await port.hibernate(agent, ref)
  }
  const why = (await moved(target, port, run)) ?? (await stillStopped(claude, id))
  if (why) {
    await port.kick(agent, ref)
    return why
  }
  const { removedAt: _removed, rmRefused: _refused, ...earlier } = readState(env, id) ?? {}
  const state: BgState = { ...earlier, sessionId, cwd: entry.cwd, ...(entry.name ? { name: entry.name } : {}), handle: agent.handle }
  writeState(env, id, state)
  const removed = await claude.exec(claude.bin, ["rm", id], { timeoutMs: ACT_TIMEOUT_MS, env: claude.env })
  if (removed.code !== 0) {
    const reason = firstLine(removed.out) || `exit ${removed.code}`
    writeState(env, id, { ...state, rmRefused: { at: now(), reason } })
    return `claude rm refused: ${reason}`
  }
  const { rmRefused: _, ...kept } = state
  writeState(env, id, { ...kept, removedAt: now() })
  if (later((await current(port, agent))?.unread_at, agent.mail_at)) await port.kick(agent, ref)
  return null
}

/**
 * removes a stopped session whose endpoint is gone from Claude's list: no hibernation to keep and no waker to run, so it only checks
 * the endpoint is still gone, no `claude attach` took it and Claude still lists it stopped, then runs `claude rm`; its transcript stays
 * for a `claude --resume` by hand
 */
async function removeOrphan({ id, entry, record }: Orphan, port: BgPort, run: Run): Promise<string | null> {
  const { claude, env, now } = run
  const sessionId = entry.sessionId
  if (!sessionId || !SESSION_ID.test(sessionId) || !entry.cwd) return "no session id or cwd"
  if (endpointOf(entry, record, await port.agents())) return "it has an endpoint again"
  const table = await run.ps()
  if (table === null) return "ps failed, so attached sessions are unknown"
  if (attachedTo(entry, attachTargets(table))) return "attached"
  const why = await stillStopped(claude, id)
  if (why) return why
  const { removedAt: _removed, rmRefused: _refused, ...earlier } = readState(env, id) ?? {}
  const state: BgState = { ...earlier, sessionId, cwd: entry.cwd, ...(entry.name ? { name: entry.name } : {}) }
  const removed = await claude.exec(claude.bin, ["rm", id], { timeoutMs: ACT_TIMEOUT_MS, env: claude.env })
  if (removed.code !== 0) {
    const reason = firstLine(removed.out) || `exit ${removed.code}`
    writeState(env, id, { ...state, rmRefused: { at: now(), reason } })
    return `claude rm refused: ${reason}`
  }
  writeState(env, id, { ...state, removedAt: now() })
  return null
}

const acts = (actions: Action[]): Act[] => actions.filter((action): action is Act => action.kind !== "keep")

async function apply(actions: Act[], port: BgPort, run: Run): Promise<Outcome[]> {
  const outcomes: Outcome[] = []
  for (const action of actions) {
    let failed: string | null
    let release: (() => void) | undefined
    try {
      release = lockSession(run.env, action.id)
      if (!release) failed = "another claude-bg run is acting on it"
      else if (action.kind === "unhibernate") {
        await port.unhibernate(action.agent)
        failed = null
      } else if (action.kind === "orphan") failed = await removeOrphan(action, port, run)
      else failed = action.kind === "stop" ? await stopWorker(action, port, run) : await removeWorker(action, port, run)
    } catch (error) {
      failed = error instanceof Error ? error.message : String(error)
    } finally {
      release?.()
    }
    outcomes.push({ action, ok: failed === null, note: failed ?? "" })
  }
  return outcomes
}

const verb = (action: Act) => (action.kind === "stop" ? "stopped" : action.kind === "unhibernate" ? "woke" : "removed")
/** the endpoint an action names, or what an orphan lacks */
const where = (action: Act): string => action.agent?.address ?? "no endpoint"

const removable = (state: BgState | undefined, now: number): boolean => !state?.removedAt && !(state?.rmRefused && now - state.rmRefused.at < RM_RETRY_MS)

/**
 * whether a worker may be due for a stop or a removal, read from the broker alone, so an idle broker never runs claude; only one
 * `swarm claude --bg` started (`recorded`) is ever removed, and a stopped one only while the last listing showed it stopped (`stopped`)
 */
function maybeDue(
  agent: AgentFacts,
  agents: AgentFacts[],
  stateOf: () => BgState | undefined,
  config: BgConfig,
  now: number,
  recorded: boolean,
  stopped: boolean,
): boolean {
  if (agent.hibernate === CLAUDE_BG_PROVIDER && agent.connections > 0) return true
  if (!agent.parent || liveChildren(agent, agents) > 0) return false
  if (recorded && stopped && (config.remove === "on_stop" || (config.remove === "historic" && agent.historic))) return removable(stateOf(), now)
  if (agent.hibernate === CLAUDE_BG_PROVIDER) return false
  return now - Date.parse(agent.worked_at) >= stopAfter(agent, config) * 1000
}

/** a Claude Code endpoint whose hooks named its session: it may run in a background session no record covers */
const claudeAgent = (agent: AgentFacts): boolean => agent.harness === "claude-code" && agent.harness_session !== null

/** what the claude-bg task remembers from one run to the next */
export interface BgTaskState {
  /** the short ids of the background sessions in the last listing, by session id */
  sessions: Map<string, string>
  /** the records the last listing covered */
  seen: Set<string>
  /** the sessions with a record the last listing showed stopped, by short id */
  stopped: Map<string, ClaudeEntry>
  listed: boolean
}

const newTaskState = (): BgTaskState => ({ sessions: new Map(), seen: new Set(), stopped: new Map(), listed: false })

/** how often the broker runs the claude-bg task: `$SCP_CLAUDE_BG_EVERY_S` (seconds or a duration, more than zero, at most 2147483 s), else 120 s; a value it cannot read is noted */
export function claudeBgEveryMs(env: Env): number {
  const raw = env.SCP_CLAUDE_BG_EVERY_S
  if (raw === undefined || raw.trim() === "") return CLAUDE_BG_EVERY_MS
  try {
    const seconds = parseSeconds(raw, "SCP_CLAUDE_BG_EVERY_S")
    if (seconds <= CLAUDE_BG_EVERY_MAX_S) return seconds * 1000
  } catch {}
  note(
    `SCP_CLAUDE_BG_EVERY_S=${raw} is not a positive number of seconds or a duration up to ${CLAUDE_BG_EVERY_MAX_S} s; the claude-bg task runs every ${CLAUDE_BG_EVERY_MS / 1000} s`,
  )
  return CLAUDE_BG_EVERY_MS
}

/** the broker's task: stops and removes idle workers by the configured policy, read again on each run */
export function claudeBgTask(env: Env = process.env, deps: ClaudeBgDeps = {}): BrokerTask {
  const state = newTaskState()
  return {
    name: "claude-bg",
    everyMs: claudeBgEveryMs(env),
    run: (context) => runBgTask(state, taskPort(context), context.log, env, deps),
  }
}

async function runBgTask(state: BgTaskState, port: BgPort, fallbackLog: (line: string) => void, env: Env, deps: ClaudeBgDeps): Promise<void> {
  const { sessions, seen, stopped } = state
  const records = readRecords(env)
  const unrecorded = (agent: AgentFacts) => {
    const id = agent.harness_session !== null ? sessions.get(agent.harness_session) : undefined
    return claudeAgent(agent) && (id === undefined || !records.has(id))
  }
  let agents = await port.agents()
  if (!records.size && !agents.some(unrecorded)) return
  const config = bgConfig(env)
  const now = deps.now ?? Date.now
  const handles = new Map([...records].flatMap(([id, record]) => (record.handle ? [[record.handle, id] as const] : [])))
  const idOf = (agent: AgentFacts) =>
    agent.harness_session !== null ? (sessions.get(agent.harness_session) ?? handles.get(agent.handle)) : handles.get(agent.handle)
  const orphaned = () =>
    config.remove !== false &&
    [...stopped].some(([id, entry]) => {
      const record = records.get(id)
      return record?.parented === true && !endpointOf(entry, record, agents) && removable(readState(env, id), now())
    })
  const isDue = () =>
    agents.some((agent) => {
      const id = idOf(agent)
      if (id !== undefined && records.has(id))
        return maybeDue(
          agent,
          agents,
          () => readState(env, id),
          { ...config, remove: removeModeOf(config, stopped.get(id)?.cwd) },
          now(),
          true,
          stopped.has(id),
        )
      return unrecorded(agent) && agent.hibernate === CLAUDE_BG_PROVIDER && agent.connections > 0
    }) || orphaned()
  if (state.listed && [...records.keys()].every((id) => seen.has(id)) && !isDue()) return
  const claude = claudeOf(env, deps)
  if (!claude) return
  const entries = await listEntries(claude, true)
  if (!entries) return
  state.listed = true
  seen.clear()
  for (const id of records.keys()) seen.add(id)
  sessions.clear()
  stopped.clear()
  for (const entry of entries)
    if (entry.kind === "background" && entry.id && SHORT_ID.test(entry.id) && entry.sessionId) {
      sessions.set(entry.sessionId, entry.id)
      if (typeof entry.pid !== "number" && records.has(entry.id)) stopped.set(entry.id, entry)
    }
  agents = await port.agents()
  if (!isDue()) return
  const ps = deps.ps ?? psTable(claude.env, claude.exec)
  const table = await ps()
  const selfPids = await (deps.ancestors ?? psAncestors(claude.env, claude.exec))()
  if (table === null || selfPids === null) return
  const actions = plan({
    entries,
    agents: await port.agents(),
    records,
    states: readStates(env, sessions.values()),
    attached: attachTargets(table),
    processes: table,
    now: now(),
    config,
    selfPids,
  })
  const log = deps.log ?? fallbackLog
  for (const { action, ok, note } of await apply(acts(actions), port, runOf(claude, env, now, ps))) {
    if (action.kind !== "unhibernate" || !ok) log(`${CLI_NAME} claude: ${ok ? verb(action) : "kept"} ${action.id} (${where(action)})${ok ? "" : `: ${note}`}`)
    if (action.kind === "unhibernate" || !records.has(action.id)) continue
    if (ok && action.kind !== "stop") stopped.delete(action.id)
    else if (ok || action.kind === "remove") {
      const { pid: _pid, ...after } = action.entry
      stopped.set(action.id, after)
    }
  }
}

const taskStatePath = (env: Env): string => join(relayDir(env as NodeJS.ProcessEnv), "claude-bg-task.json")

const strings = (value: unknown): string[] => (Array.isArray(value) ? value.filter((one): one is string => typeof one === "string") : [])

function pairs<T>(value: unknown, valid: (one: unknown) => one is T): [string, T][] {
  if (!Array.isArray(value)) return []
  return value.filter((pair): pair is [string, T] => Array.isArray(pair) && pair.length === 2 && typeof pair[0] === "string" && valid(pair[1]))
}

export function readTaskState(env: Env): BgTaskState {
  try {
    const raw = JSON.parse(readFileSync(taskStatePath(env), "utf8")) as Record<string, unknown> | null
    return {
      sessions: new Map(pairs(raw?.sessions, (one): one is string => typeof one === "string")),
      seen: new Set(strings(raw?.seen)),
      stopped: new Map(pairs(raw?.stopped, (one): one is ClaudeEntry => one !== null && typeof one === "object" && !Array.isArray(one))),
      listed: raw?.listed === true,
    }
  } catch {
    return newTaskState()
  }
}

export function writeTaskState(env: Env, state: BgTaskState): void {
  const path = taskStatePath(env)
  const value = { sessions: [...state.sessions], seen: [...state.seen], stopped: [...state.stopped], listed: state.listed }
  writePrivate(path, `${JSON.stringify(value)}\n`)
}

/** one run of the claude-bg task on `port` with what the last run learnt, kept in `<relay dir>/claude-bg-task.json` */
export async function runBgTaskFromFile(env: Env, port: BgPort, log: (line: string) => void, deps: ClaudeBgDeps = {}): Promise<void> {
  const state = readTaskState(env)
  try {
    await runBgTask(state, port, log, env, deps)
  } finally {
    try {
      writeTaskState(env, state)
    } catch {}
  }
}

/** `swarm claude-bg-task`: one run of the broker's claude-bg task on the broker's socket as the human; a native broker runs it on the task's interval */
export async function claudeBgTaskCommand(env: Env = process.env, deps: ClaudeBgDeps = {}): Promise<number> {
  let opened: Awaited<ReturnType<typeof socketPort>>
  try {
    opened = await socketPort(env)
  } catch (error) {
    note(`${CLI_NAME} claude-bg-task: no relay broker (${error instanceof Error ? error.message : String(error)})`)
    return 1
  }
  try {
    await runBgTaskFromFile(env, opened.port, (line) => console.error(line), deps)
    return 0
  } catch (error) {
    console.error(`relay broker: task claude-bg failed: ${error instanceof Error ? error.message : String(error)}`)
    return 1
  } finally {
    opened.close()
  }
}

/** the broker over its socket as the human: `agents`, and `hibernate` with an endpoint, which also runs a due waker */
export async function socketPort(env: Env): Promise<{ port: BgPort; close(): void }> {
  const dir = relayDir(env as NodeJS.ProcessEnv)
  const client = await connectBroker(dir, undefined, { env })
  try {
    await client.hello({ human: true, tty: terminalAttached(process, false), cwd: safeCwd(), brief: true })
  } catch (error) {
    client.close()
    throw error
  }
  const agents = async () => (await client.request<{ agents: AgentFacts[] }>("agents")).agents
  /** the broker refuses the call when the address no longer names the planned endpoint; one that ignores `id` is caught after */
  const hibernate = async (agent: AgentFacts, wake: string, ref?: string) => {
    const result = await client.request<{ endpoint?: { id?: string } }>("hibernate", {
      endpoint: agent.address,
      id: agent.id,
      wake,
      ...(ref ? { ref } : {}),
    })
    if (result.endpoint?.id !== agent.id) throw new Error(`${agent.address} is another endpoint now`)
  }
  return {
    port: {
      agents,
      hibernate: (agent, ref) => hibernate(agent, CLAUDE_BG_PROVIDER, ref),
      unhibernate: (agent) => hibernate(agent, "none"),
      kick: (agent, ref) => hibernate(agent, CLAUDE_BG_PROVIDER, ref),
    },
    close: () => client.close(),
  }
}

/** free memory, in percent, below which a session that dies as it starts is put down to memory pressure */
const LOW_MEMORY_PCT = 20
/** free memory, in percent, below which `swarm claude --bg` warns before it starts a session */
export const CRITICAL_MEMORY_PCT = 10
const CONFIRM_S = 5
const CONFIRM_MAX_S = 600
const CONFIRM_TICK_MS = 200
/** how long a session listed with no process gets to show one */
const RELIST_MS = 1000
/** the longest one broker call of the confirm watch may take */
const BROKER_MS = 1000

/**
 * free memory in percent of RAM, best effort: `$SCP_MEMORY_FREE_PCT` when set, else on macOS `kern.memorystatus_level` (what
 * `memory_pressure` prints as the free percentage), else `MemAvailable` of `MemTotal` in /proc/meminfo; undefined when unknown
 */
export function memoryFreePct(env: Env): number | undefined {
  const given = env.SCP_MEMORY_FREE_PCT?.trim()
  if (given) return /^\d+(\.\d+)?$/.test(given) && Number(given) <= 100 ? Math.floor(Number(given)) : undefined
  try {
    if (process.platform === "darwin") {
      const run = spawnSync("/usr/sbin/sysctl", ["-n", "kern.memorystatus_level"], { encoding: "utf8", stdio: ["ignore", "pipe", "ignore"], timeout: 2000 })
      const level = run.status === 0 ? run.stdout.trim() : ""
      return /^\d+$/.test(level) && Number(level) <= 100 ? Number(level) : undefined
    }
    const info = readFileSync("/proc/meminfo", "utf8")
    const kb = (key: string) => Number(new RegExp(`^${key}:\\s+(\\d+) kB$`, "m").exec(info)?.[1] ?? Number.NaN)
    const total = kb("MemTotal")
    const available = kb("MemAvailable")
    return total > 0 && available >= 0 ? Math.floor((Math.min(available, total) * 100) / total) : undefined
  } catch {
    return undefined
  }
}

/** what a launch failure adds when free memory is low: memory pressure as its likely cause */
export function memoryHint(env: Env): string {
  const free = memoryFreePct(env)
  return free !== undefined && free < LOW_MEMORY_PCT ? `; free memory is at ${free}%, so memory pressure likely killed it` : ""
}

/** how long `swarm claude --bg` watches a session it started: `$SCP_CLAUDE_BG_CONFIRM_S` (seconds or a duration, 0 never), else 5 s */
export function confirmWindowMs(env: Env): number {
  const raw = env.SCP_CLAUDE_BG_CONFIRM_S
  const value = raw === undefined || raw.trim() === "" ? undefined : seconds(raw)
  return Math.min(value ?? CONFIRM_S, CONFIRM_MAX_S) * 1000
}

const hasProcess = (entry: ClaudeEntry): entry is ClaudeEntry & { pid: number } => typeof entry.pid === "number" && Number.isInteger(entry.pid) && entry.pid > 0

/** an entry whose listed process still runs */
const running = (entry: ClaudeEntry): entry is ClaudeEntry & { pid: number } => hasProcess(entry) && alive(entry.pid)

const pause = (ms: number) => new Promise<void>((done) => setTimeout(done, ms))

/** what `promise` resolves with, or undefined once it fails or `ms` passed */
async function within<T>(promise: Promise<T>, ms: number): Promise<T | undefined> {
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await Promise.race([
      promise.catch(() => undefined),
      new Promise<undefined>((done) => {
        timer = setTimeout(() => done(undefined), Math.max(0, ms))
      }),
    ])
  } finally {
    clearTimeout(timer)
  }
}

/** how a background session started: why it died, else the endpoint the broker shows for its session and whether the watch asked the broker */
export type StartOutcome = { died: string } | { endpoint?: AgentFacts; asked: boolean }

/**
 * how the background session `id` started: it runs once its endpoint is claimed under its session id, or while its process lives through the
 * confirm window, and the endpoint is the one a connection holds for its session, else one its session's claims made. A session `claude agents
 * --json --all` does not list, or a failed listing, is not watched. A death is recorded as `failed` in its state file
 */
export async function startOutcome(id: string, handle: string, env: Env, deps: ClaudeBgDeps = {}): Promise<StartOutcome> {
  const windowMs = confirmWindowMs(env)
  const claude = claudeOf(env, deps)
  if (windowMs === 0 || !claude) return { asked: false }
  const now = deps.now ?? Date.now
  const deadline = now() + windowMs
  const bound = () => Math.min(BROKER_MS, Math.max(0, deadline - now()))
  const find = async () => (await listEntries(claude, true))?.find((one) => one.id === id)
  const failed = (entry: ClaudeEntry, reason: string): StartOutcome => {
    if (typeof entry.sessionId === "string" && typeof entry.cwd === "string")
      try {
        writeState(env, id, { sessionId: entry.sessionId, cwd: entry.cwd, ...(entry.name ? { name: entry.name } : {}), handle, failed: { at: now(), reason } })
      } catch {}
    return { died: reason }
  }
  const why = (entry: ClaudeEntry, pid = hasProcess(entry) ? entry.pid : undefined): string => {
    if (pid === undefined) return `claude agents shows it${entry.state ? ` ${entry.state}` : ""} with no process`
    return `its process ${pid} exited${!hasProcess(entry) && entry.state ? `, and claude agents shows it ${entry.state}` : ""}`
  }
  let entry = await find()
  if (!entry) return { asked: false }
  const opening = socketPort(env)
  let broker = await within(opening, bound())
  if (!broker) void opening.then((late) => late.close()).catch(() => {})
  let asked = false
  let shown: AgentFacts | undefined
  const claimed = async (sessionId: string | undefined): Promise<boolean> => {
    if (!broker || !sessionId) return false
    const agents = await within(broker.port.agents(), bound())
    if (agents === undefined) {
      broker.close()
      broker = undefined
      return false
    }
    asked = true
    const own = agents.filter((agent) => agent.harness_session === sessionId || agent.surface === sessionId)
    const held = own.find((agent) => agent.connections > 0)
    shown = held ?? own[0]
    return held !== undefined
  }
  const outcome = (): StartOutcome => ({ ...(shown ? { endpoint: shown } : {}), asked })
  try {
    if (!running(entry)) {
      if (await claimed(entry.sessionId)) return outcome()
      await pause(Math.min(RELIST_MS, windowMs))
      const again = await find()
      if (!again) return outcome()
      if (!running(again)) return (await claimed(again.sessionId)) ? outcome() : failed(again, why(again))
      entry = again
    }
    let pid = entry.pid!
    for (;;) {
      if (!alive(pid)) {
        const after = await find()
        if (after && running(after)) {
          entry = after
          pid = after.pid
          continue
        }
        return failed(after ?? entry, why(after ?? entry, pid))
      }
      if ((await claimed(entry.sessionId)) || now() >= deadline) return outcome()
      await pause(CONFIRM_TICK_MS)
    }
  } finally {
    broker?.close()
  }
}

/** the short ids whose state file records a failed start and no removal */
function failedIds(env: Env): Set<string> {
  return new Set(readAllStates(env).flatMap((state) => (typeof state.failed === "object" && state.failed !== null && !state.removedAt ? [state.id] : [])))
}

/** the Claude Code session the caller runs in, by its session id */
const selfSessions = (env: Env): Set<string> => new Set(env.CLAUDE_CODE_SESSION_ID ? [env.CLAUDE_CODE_SESSION_ID] : [])

type Role = "orchestrator" | "worker" | "unknown"

const roleOf = (agent: AgentFacts | undefined): Role => (!agent ? "unknown" : !agent.parent || agent.children > 0 ? "orchestrator" : "worker")

/** `swarm claude ls [--all] [--json]`: the background sessions with their SCP role, orchestrators first */
async function lsCommand(argv: string[], env: Env, out: (line: string) => void, deps: ClaudeBgDeps): Promise<number> {
  const all = argv.includes("--all")
  const json = argv.includes("--json")
  const unknown = argv.find((arg) => arg !== "--all" && arg !== "--json")
  if (unknown !== undefined) throw new RelayUsage(`${CLI_NAME} claude ls takes --all and --json, not ${unknown}`)
  const claude = claudeOf(env, deps)
  if (!claude) throw new RelayUsage("claude is not on PATH")
  const fetched = await listEntries(claude, all)
  if (!fetched) throw new Error(`${CLI_NAME} claude: claude agents --json failed`)
  const failed = failedIds(env)
  const hidden = all || !failed.size ? [] : ((await listEntries(claude, true)) ?? [])
  const shown = new Set(fetched.map((entry) => entry.id))
  const entries = [...fetched, ...hidden.filter((entry) => entry.id && failed.has(entry.id) && !shown.has(entry.id) && !running(entry))]
  const records = readRecords(env)
  let agents: AgentFacts[] | undefined
  try {
    const { port, close } = await socketPort(env)
    try {
      agents = await port.agents()
    } finally {
      close()
    }
  } catch (error) {
    note(`${CLI_NAME} claude: no endpoints, so every role shows unknown (${error instanceof Error ? error.message : String(error)})`)
  }
  const policy = new Map<string, string>()
  if (agents) {
    const table = await (deps.ps ?? psTable(claude.env, claude.exec))()
    const config = bgConfig(env)
    const listed = all ? entries : await listEntries(claude, true)
    for (const action of plan({
      entries: listed ?? entries,
      agents,
      records,
      states: readStates(env, stateIds(records, listed ?? entries)),
      attached: table === null ? new Set() : attachTargets(table),
      processes: table,
      now: (deps.now ?? Date.now)(),
      config,
      self: selfSessions(env),
      selfPids: (await (deps.ancestors ?? psAncestors(claude.env, claude.exec))()) ?? new Set(),
    }))
      if (action.kind !== "unhibernate")
        policy.set(
          action.id,
          action.kind === "keep"
            ? `kept: ${action.reason}`
            : table === null
              ? "ps failed, so attached is unknown"
              : `due: ${action.kind === "orphan" ? "remove, no endpoint" : action.kind}`,
        )
  }
  const known = agents ?? []
  const rows = entries
    .filter((entry) => entry.kind === "background" && typeof entry.id === "string")
    .map((entry) => {
      const record = records.get(entry.id!)
      const agent = endpointOf(entry, record, known)
      return {
        id: entry.id!,
        name: entry.name ?? null,
        state: failed.has(entry.id!) && !running(entry) ? "failed" : (entry.state ?? null),
        status: entry.status ?? null,
        role: roleOf(agent),
        endpoint: agent?.address ?? null,
        cwd: entry.cwd ?? null,
        swarm: record !== undefined,
        policy: policy.get(entry.id!) ?? null,
      }
    })
    .sort((a, b) => Number(b.role === "orchestrator") - Number(a.role === "orchestrator"))
  if (json) out(JSON.stringify(rows))
  else if (!rows.length) note(`${CLI_NAME} claude: no background sessions`)
  else
    printTable([
      ["ID", "NAME", "STATE", "ROLE", "ENDPOINT", "POLICY", "CWD"],
      ...rows.map((row) => [
        row.id,
        row.name ?? "",
        [row.state, row.status].filter(Boolean).join("/"),
        row.role,
        row.endpoint ?? "-",
        row.policy ?? "-",
        row.cwd ?? "",
      ]),
    ])
  return 0
}

/**
 * `swarm claude prune [--dry-run] [--stop-only] [--older-than <dur>]`: stops and removes finished workers now, with the policy's guards;
 * `--unhibernate-unrecorded` only clears the `claude-bg` hibernation of sessions `swarm claude --bg` did not start
 */
async function pruneCommand(argv: string[], env: Env, out: (line: string) => void, deps: ClaudeBgDeps): Promise<number> {
  let dryRun = false
  let stopOnly = false
  let unrecorded = false
  let olderThanS: number | undefined
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!
    if (arg === "--dry-run") dryRun = true
    else if (arg === "--stop-only") stopOnly = true
    else if (arg === "--unhibernate-unrecorded") unrecorded = true
    else if (arg === "--older-than" || arg.startsWith("--older-than=")) {
      const value = arg === "--older-than" ? argv[++i] : arg.slice("--older-than=".length)
      if (value === undefined) throw new RelayUsage(`${CLI_NAME} claude prune --older-than takes a duration such as 30m, 2h or 1d`)
      try {
        olderThanS = parseSeconds(value, "--older-than")
      } catch (error) {
        throw new RelayUsage(error instanceof Error ? error.message : String(error))
      }
    } else throw new RelayUsage(`${CLI_NAME} claude prune takes --dry-run, --stop-only, --older-than <duration> and --unhibernate-unrecorded, not ${arg}`)
  }
  if (unrecorded && (stopOnly || olderThanS !== undefined))
    throw new RelayUsage(`${CLI_NAME} claude prune --unhibernate-unrecorded stops nothing: it does not go with --stop-only or --older-than`)
  const claude = claudeOf(env, deps)
  if (!claude) throw new RelayUsage("claude is not on PATH")
  let opened: Awaited<ReturnType<typeof socketPort>>
  try {
    opened = await socketPort(env)
  } catch (error) {
    throw new Error(
      `${CLI_NAME} claude prune needs the relay broker, which knows each session's endpoint (${error instanceof Error ? error.message : String(error)}); start it with ${CLI_NAME} daemon`,
    )
  }
  try {
    const entries = await listEntries(claude, true)
    if (!entries) throw new Error(`${CLI_NAME} claude: claude agents --json --all failed`)
    if (unrecorded) return await unhibernateUnrecorded(entries, readRecords(env), opened.port, dryRun, out)
    const ps = deps.ps ?? psTable(claude.env, claude.exec)
    const table = await ps()
    const selfPids = await (deps.ancestors ?? psAncestors(claude.env, claude.exec))()
    if (table === null || selfPids === null) throw new Error(`${CLI_NAME} claude: ps failed, so attached sessions are unknown`)
    const records = readRecords(env)
    const now = deps.now ?? Date.now
    const actions = plan({
      entries,
      agents: await opened.port.agents(),
      records,
      states: readStates(env, stateIds(records, entries)),
      attached: attachTargets(table),
      processes: table,
      now: now(),
      config: bgConfig(env),
      ...(olderThanS !== undefined ? { olderThanS } : {}),
      stopOnly,
      retryRefused: true,
      self: selfSessions(env),
      selfPids,
    })
    for (const action of actions) if (action.kind === "keep") out(`keep ${action.id}${action.agent ? ` ${action.agent.address}` : ""}: ${action.reason}`)
    const acting = acts(actions).filter((action) => action.kind !== "unhibernate")
    if (dryRun) {
      for (const action of acting) out(`would ${action.kind === "orphan" ? "remove" : action.kind} ${action.id} ${where(action)}`)
      return 0
    }
    let failed = 0
    for (const { action, ok, note: why } of await apply(acting, opened.port, runOf(claude, env, now, ps))) {
      if (!ok) failed++
      out(ok ? `${verb(action)} ${action.id} ${where(action)}` : `kept ${action.id} ${where(action)}: ${why}`)
    }
    return failed ? 1 : 0
  } finally {
    opened.close()
  }
}

/** clears the `claude-bg` hibernation of every endpoint whose listed session has no launcher record; stops, removes and respawns nothing */
async function unhibernateUnrecorded(
  entries: ClaudeEntry[],
  records: Map<string, BgRecord>,
  port: BgPort,
  dryRun: boolean,
  out: (line: string) => void,
): Promise<number> {
  const ids = new Map(
    entries.flatMap((entry) =>
      entry.id && SHORT_ID.test(entry.id) && entry.sessionId && !records.has(entry.id) ? [[entry.sessionId, entry.id] as const] : [],
    ),
  )
  let failed = 0
  for (const agent of await port.agents()) {
    const id = agent.hibernate === CLAUDE_BG_PROVIDER && agent.harness_session !== null ? ids.get(agent.harness_session) : undefined
    if (id === undefined) continue
    const stopped = entries.some((entry) => entry.id === id && typeof entry.pid !== "number")
    const after = stopped ? ": it stays stopped, and a message waits in its mailbox" : ""
    if (dryRun) {
      out(`would unhibernate ${id} ${agent.address}${after}`)
      continue
    }
    try {
      await port.unhibernate(agent)
      out(`unhibernated ${id} ${agent.address}${after}`)
    } catch (error) {
      failed++
      out(`kept ${id} ${agent.address}: ${error instanceof Error ? error.message : String(error)}`)
    }
  }
  return failed ? 1 : 0
}

/** `swarm claude ls` and `swarm claude prune` */
export async function claudeBgCommand(
  verbName: "ls" | "prune",
  argv: string[],
  env: Env = process.env,
  out: (line: string) => void = (line) => void process.stdout.write(`${line}\n`),
  deps: ClaudeBgDeps = {},
): Promise<number> {
  return verbName === "ls" ? lsCommand(argv, env, out, deps) : pruneCommand(argv, env, out, deps)
}

const decline = (out: (text: string) => void, reason: string): number => {
  out(`${JSON.stringify({ declined: reason })}\n`)
  return 77
}

/**
 * puts the run's wake ticket in the scp server env of a session's MCP config, or takes a stale one out, so the revived session's shim takes
 * its endpoint back with it (SPEC section 6.4 rule 6); a server whose command is gone runs this CLI's mount instead, and under SCP_NATIVE=mcp a
 * saved SCP_NATIVE=1 becomes mcp. False when the config cannot be read or written
 */
function armTicket(file: string, ticket: string | undefined, env: Env, origin?: string): boolean {
  let temp: string | undefined
  try {
    const config = JSON.parse(readFileSync(file, "utf8")) as { mcpServers?: { scp?: { command?: unknown; args?: unknown; env?: Record<string, string> } } }
    const scp = config.mcpServers?.scp
    if (!scp || typeof scp !== "object") return false
    const vars = scp.env && typeof scp.env === "object" ? scp.env : {}
    const stale = goneCommand(scp.command)
    if (vars.SCP_WAKE_TICKET === ticket && vars.SCP_HARNESS_ORIGIN === origin && !stale && pinMode(vars, env) === vars) return true
    const { SCP_WAKE_TICKET: _, SCP_HARNESS_ORIGIN: __, ...rest } = pinMode(vars, env)
    const armed = { ...rest, ...(ticket ? { SCP_WAKE_TICKET: ticket } : {}), ...(origin ? { SCP_HARNESS_ORIGIN: origin } : {}) }
    if (stale) {
      const mount = mcpMount(SELF, mcpWords([String(scp.command), ...(Array.isArray(scp.args) ? scp.args.map(String) : [])], CLAUDE_MCP), env)
      scp.command = mount.argv[0]
      scp.args = mount.argv.slice(1)
      scp.env = mountVars(armed, mount)
    } else scp.env = armed
    const candidate = `${file}.${crypto.randomUUID()}.tmp`
    const fd = openSync(candidate, "wx", 0o600)
    temp = candidate
    try {
      writeFileSync(fd, `${JSON.stringify(config, null, 2)}\n`)
    } finally {
      closeSync(fd)
    }
    renameSync(temp, file)
    return true
  } catch {
    if (temp) {
      try {
        unlinkSync(temp)
      } catch {}
    }
    return false
  }
}

/**
 * a resume Claude Code brought back under a new short id `moved`: its `<moved>.json` links to the session file the resume ran with, and its
 * state carries the new session id, so the policy stops it again and its next wake resumes the new session
 */
async function followResume(env: Env, claude: Claude, moved: string, state: BgState, record: BgRecord | undefined): Promise<void> {
  const dir = bgDir(env)
  if (record) {
    const link = join(dir, `${moved}.json`)
    try {
      unlinkSync(link)
    } catch {}
    try {
      symlinkSync(basename(record.file), link)
    } catch {}
  }
  const sessionId = (await listEntries(claude, true))?.find((one) => one.id === moved && one.kind === "background")?.sessionId
  if (sessionId && SESSION_ID.test(sessionId) && sessionId.startsWith(moved)) writeState(env, moved, { ...state, sessionId })
}

/** whether Claude Code's transcripts are readable and none of them is the session's: its transcript is gone, so no resume can bring it back */
function transcriptGone(env: Env, sessionId: string): boolean {
  const root = claudeTranscripts(env)
  let projects: string[]
  try {
    projects = readdirSync(root)
  } catch {
    return false
  }
  return !projects.some((project) => existsSync(join(root, project, `${sessionId}.jsonl`)))
}

/**
 * `swarm claude-wake`, the broker's built-in `claude-bg` waker: the ref is the revive record (or the bare session id) of a worker the policy
 * stopped or removed. A stopped session is respawned; a removed one is resumed in the background in its own directory, with its MCP config
 * when `swarm claude --bg` started it. Either way the run's wake ticket goes into that config first, so the session's shim takes the same
 * endpoint back with it; a session without one has no config to arm. It wakes only the endpoint's own session: the handle its stop saved,
 * else the harness session its hooks reported, else its launcher record's handle must match, and never one with neither a record nor a
 * saved stop
 */
export async function claudeWakeCommand(env: Env = process.env, deps: ClaudeBgDeps & { stdout?: (text: string) => void } = {}): Promise<number> {
  const out = deps.stdout ?? ((text: string) => void process.stdout.write(text))
  const revive = reviveRecord(env.SCP_WAKE_REF ?? "")
  const ref = refSession(env.SCP_WAKE_REF ?? "")
  const id = ref.slice(0, 8)
  if (!SESSION_ID.test(ref) || !SHORT_ID.test(id)) return decline(out, "unresumable")
  const ticket = env.SCP_WAKE_TICKET && WAKE_TICKET.test(env.SCP_WAKE_TICKET) ? env.SCP_WAKE_TICKET : undefined
  if (env.SCP_WAKE_TICKET && !ticket) return 1
  const claude = claudeOf(env, deps)
  if (!claude) {
    note(`${CLI_NAME} claude-wake: claude is not on PATH`)
    return 1
  }
  const entries = await listEntries(claude, true)
  if (!entries) {
    note(`${CLI_NAME} claude-wake: claude agents --json --all failed`)
    return 1
  }
  const entry = entries.find((one) => one.sessionId === ref || (one.id === id && one.kind === "background"))
  const record = readRecords(env).get(id)
  const state = readState(env, id)
  const handles = [env.SCP_WAKE_HANDLE, env.SCP_WAKE_ENDPOINT?.slice(env.SCP_WAKE_ENDPOINT.lastIndexOf("/") + 1)].filter(
    (handle): handle is string => handle !== undefined,
  )
  const owned =
    state?.handle !== undefined
      ? handles.every((handle) => handle === state.handle)
      : env.SCP_WAKE_SESSION
        ? env.SCP_WAKE_SESSION === ref
        : record !== undefined && handles.every((handle) => handle === record.handle)
  if (
    (!record && !state) ||
    (entry?.sessionId !== undefined && entry.sessionId !== ref) ||
    !owned ||
    (revive && (revive.harness !== "claude-code" || (state !== undefined && state.sessionId !== revive.session)))
  )
    return decline(out, "unresumable")
  const moved = entry || !state?.movedTo ? undefined : entries.find((one) => one.id === state.movedTo && one.kind === "background")
  const listed = entry ?? moved
  if (record && !armTicket(record.file, ticket, env, listed ? undefined : ref)) {
    note(`${CLI_NAME} claude-wake: could not update the wake ticket`)
    return 1
  }
  if (listed && typeof listed.pid === "number") return 0
  if (listed?.id) {
    const run = await claude.exec(claude.bin, ["respawn", listed.id], { timeoutMs: ACT_TIMEOUT_MS, env: claude.env })
    if (run.code === 0) return 0
    note(`${CLI_NAME} claude-wake: claude respawn ${listed.id} failed: ${firstLine(run.out) || `exit ${run.code}`}`)
    return 1
  }
  if (!state || state.sessionId !== ref) return decline(out, "unresumable")
  let dir = false
  try {
    dir = statSync(state.cwd).isDirectory()
  } catch {}
  if (!dir || transcriptGone(env, ref)) return decline(out, "gone")
  const prompt = await wakePrompt(env, deps)
  const run = await claude.exec(
    claude.bin,
    [
      "--bg",
      "--resume",
      ref,
      ...(state.name && SAFE_NAME.test(state.name) ? ["--name", state.name] : []),
      prompt,
      ...(record ? ["--mcp-config", record.file] : []),
    ],
    { timeoutMs: ACT_TIMEOUT_MS, env: claude.env, cwd: state.cwd },
  )
  if (run.code === 0) {
    const { removedAt: _removed, movedTo: _moved, ...resumed } = state
    const to = BACKGROUNDED.exec(run.out)?.[1]
    writeState(env, id, to && to !== id ? { ...resumed, movedTo: to } : resumed)
    if (to && to !== id) await followResume(env, claude, to, resumed, record)
    return 0
  }
  note(`${CLI_NAME} claude-wake: claude --bg --resume failed: ${firstLine(run.out) || `exit ${run.code}`}`)
  return 1
}
