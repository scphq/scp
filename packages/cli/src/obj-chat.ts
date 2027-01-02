import { type ChildProcess, spawn, spawnSync } from "node:child_process"
import { randomUUID } from "node:crypto"
import { closeSync, fstatSync, openSync, readSync } from "node:fs"
import { join, resolve } from "node:path"
import { text as readAll } from "node:stream/consumers"
import { BrokerUnavailable, connectBroker, type RelayClient, relayDir } from "@scp-dev/broker"
import {
  brokerStopping,
  CLI_NAME,
  type Envelope,
  handbackOutput,
  objContextText,
  parseTimestamp,
  PEEK,
  peekAnchor,
  type PeekDigest,
  readText,
  RelayError,
} from "@scp-dev/core"
import { RelayUsage, spawnEnvironment } from "./common"
import { cutBytes, OBJ_TEXT_BYTES } from "./obj-fleet"
import { whichOnPath } from "./path-lookup"
import { codexChatFlags, sideChatArgs, sideChatLimits, sideChatProgram } from "./side-chat-limits"
import { museFirstRun, museResumeBase, resumeArgv } from "./spawn"
import { shimArgv } from "./win-shim"

/** what a broker hands `swarm obj-chat` on stdin (SPEC 1.2 section 21.10): one side chat to run */
export type ChatInput = {
  chat: string
  /** the chat's own endpoint handle, `chat-<6>` */
  endpoint: string
  /** the one-time launch credential `obj_chat_state` presents */
  token: string
  source: string | null
  item: string | null
  at_seq: number | null
  harness: string | null
  session: string | null
  transcript: string | null
  cwd: string | null
  mode: "fork" | "seeded"
  seed: string
  peek_digest?: PeekDigest
  chat_sync?: true
}

type SeededFamily = "codex" | "grok" | "muse"

/** Private to one launcher, its chat and its working directory. */
export type ChatState = {
  forked: string | null
  seededSession?: { family: SeededFamily; id: string } | null
  disabled?: boolean
  turns: { human: string; chat: string }[]
  bytes?: number
  omitted?: number
}

export type ChatTurn = { argv: string[]; json: boolean; adapter?: SeededFamily; id?: string }

export const TRANSCRIPT_BYTES = 64 * 1024
const TURN_TIMEOUT_MS = 15 * 60_000
const INBOX_WAIT_S = 20
/** how long the launcher tries to get its broker back before it exits */
export const RECONNECT_MS = 60_000

/** What the person wrote, as it goes into every prompt: behind a fixed label, so no harness can read its first characters as an option. */
const said = (text: string) => `Person: ${text}`

/** the headless prompt form of each harness a seeded chat runs, the prompt after `--` where the harness is known to end its options there */
const HEADLESS: Record<string, (prompt: string) => string[]> = {
  claude: (prompt) => ["claude", "-p", "--", prompt],
  codex: (prompt) => ["codex", "exec", "--skip-git-repo-check", "--", prompt],
  agy: (prompt) => ["agy", "-p", prompt],
  grok: (prompt) => ["grok", "-p", prompt],
  pi: (prompt) => ["pi", "-p", prompt],
  opencode: (prompt) => ["opencode", "run", prompt],
  muse: (prompt) => ["muse", "exec", prompt],
}

/** the harness family a harness name or label belongs to */
export function harnessFamily(harness: string): string {
  return sideChatProgram(harness)?.program ?? harness
}

/** whether the launcher forks a harness's session natively: only claude reports the forked session's id, so grok runs seeded */
export function forks(harness: string): boolean {
  return harnessFamily(harness) === "claude"
}

const USAGE = `${CLI_NAME} obj-chat reads one JSON line on stdin: {scp: 1, event: "chat", chat, endpoint, token, harness, mode, seed, ...}`

function validDigest(value: unknown, input: ChatInput): value is PeekDigest {
  if (!input.item || !input.at_seq || !value || typeof value !== "object" || Object.keys(value).length !== 3) return false
  const digest = value as PeekDigest
  if (digest.at_seq !== input.at_seq || !Array.isArray(digest.turns) || !digest.turns.length || digest.turns.length > PEEK.turnsMax) return false
  const anchor = peekAnchor(input.seed, input.item, input.at_seq)
  const utc = (stamp: unknown) => (typeof stamp === "string" && /(?:[Zz]|\+00:00)$/.test(stamp) ? parseTimestamp(stamp) : null)
  if (!anchor || anchor.at > Date.now() || utc(digest.at) !== anchor.at) return false
  let previous = -Infinity
  for (const turn of digest.turns) {
    if (!turn || Object.keys(turn).length !== 3 || (turn.role !== "user" && turn.role !== "assistant")) return false
    const at = utc(turn.at)
    if (at === null || at > anchor.at || at < previous) return false
    previous = at
    const text = turn.text
    if (
      typeof text !== "string" ||
      !text.trim() ||
      text.length > PEEK.turnChars ||
      /[\ud800-\udfff]/u.test(text) ||
      readText(text, PEEK.turnChars).text !== text
    )
      return false
  }
  return size(JSON.stringify(digest)) <= PEEK.totalBytes
}

/** the stdin line checked: a chat event with its id, endpoint and launch credential; a fork falls back to seeded where the launcher has none */
export function chatInput(line: string): ChatInput {
  let parsed: Record<string, unknown>
  try {
    parsed = JSON.parse(line) as Record<string, unknown>
  } catch {
    throw new RelayUsage(USAGE)
  }
  const text = (key: string) => (typeof parsed[key] === "string" && parsed[key] ? (parsed[key] as string) : null)
  if (parsed?.scp !== 1 || parsed.event !== "chat" || !text("chat") || !text("endpoint") || !text("token")) throw new RelayUsage(USAGE)
  const harness = text("harness")
  const session = text("session")
  const native = harness !== null && forks(harness) && session !== null
  const mode = parsed.mode === "seeded" || !native ? "seeded" : "fork"
  const input: ChatInput = {
    chat: text("chat")!,
    endpoint: text("endpoint")!,
    token: text("token")!,
    source: text("source"),
    item: text("item"),
    at_seq: typeof parsed.at_seq === "number" ? parsed.at_seq : null,
    harness,
    session,
    transcript: text("transcript"),
    cwd: text("cwd"),
    mode,
    seed: typeof parsed.seed === "string" ? parsed.seed : "",
  }
  if (parsed.chat_sync === true) input.chat_sync = true
  if (parsed.mode === "seeded" && validDigest(parsed.peek_digest, input)) input.peek_digest = parsed.peek_digest
  return input
}

/** the item's context the seed carries, as text: the server's `{context, at_seq}`, or the seed itself when it is plain text */
export function seedText(seed: string): string {
  try {
    const parsed = JSON.parse(seed) as { context?: unknown }
    if (parsed && typeof parsed === "object" && parsed.context) return objContextText(parsed.context)
  } catch {}
  return seed.trim()
}

/** what a side chat is told first: it may look and answer, and change nothing */
export const CHAT_RULES =
  "You are a side chat about a decision. You answer a person's questions from the context below. You change nothing: no files, no commands with effects, no messages to other agents."

/** the environment a chat's harness runs in: none of the launcher's relay identity, and marked so its hooks and tools stay off the relay */
export function chatEnvironment(env: NodeJS.ProcessEnv, chat: string, additions: Record<string, string> = {}): Record<string, string> {
  const { SCP_OBJ_CHAT_REMOTE_PEEK: _consent, ...parent } = env
  const result = spawnEnvironment(parent, additions)
  const secrets = new Set([
    "SCP_TOKEN",
    "SCP_OBJ_PROVIDER_SECRET",
    "SCP_OBJECTIVES_SECRET",
    "SCP_OBJECTIVES_SECRET_ENV",
    "JUDGE_API_KEY",
    "SCP_JUDGE_KEY",
    "SCP_MACHINE_WAKE_SECRET",
    "SCP_WAKE_TICKET",
  ])
  for (const [key, value] of Object.entries(result)) {
    if (key.toUpperCase() === "SCP_OBJECTIVES_SECRET_ENV") secrets.add(value.toUpperCase())
  }
  for (const key of Object.keys(result)) {
    const upper = key.toUpperCase()
    if (secrets.has(upper) || (key !== upper && Object.hasOwn(additions, upper))) delete result[key]
  }
  return { ...result, SCP_OBJ_CHAT: chat }
}

/** the most a chat's prompt holds: one process argument, under the smallest per-argument limit of the systems it runs on */
export const PROMPT_BYTES = 120 * 1024
const CONTEXT_BYTES = 24 * 1024

const size = (text: string) => Buffer.byteLength(text, "utf8")
const claudePrompt = (text: string) => text.replaceAll("@", "＠")

/**
 * Keep the rules, decision context, digest and question within {@link PROMPT_BYTES}.
 * Newer chat turns take priority over older ones and the transcript fills the remaining space.
 */
export function seededPrompt(input: ChatInput, tail: string, state: ChatState, text: string): string {
  const render = harnessFamily(input.harness ?? "") === "claude" ? claudePrompt : (text: string) => text
  const context = cutBytes(render(seedText(input.seed)), CONTEXT_BYTES)
  const head = [CHAT_RULES, context ? `Context:\n${context}` : ""].filter(Boolean)
  if (input.peek_digest) head.push(`The working agent's earlier turns (quoted, read-only, redacted):\n${render(JSON.stringify(input.peek_digest.turns))}`)
  const available = PROMPT_BYTES - size(head.join("\n\n")) - 2
  const ask = cutBytes(render(said(text)), available)
  let room = available - size(ask)
  const omission = (n: number) => (n ? `(${n} earlier turns of this chat are left out.)` : "")
  const omitted = state.omitted ?? 0
  const turns: string[] = []
  for (let at = state.turns.length - 1; at >= 0; at--) {
    const turn = render(`${said(state.turns[at]!.human)}\n\nYou: ${state.turns[at]!.chat}`)
    const older = omitted + at
    const budget = room - 2 - (older ? size(omission(older)) + 2 : 0)
    if (budget <= 0 || (turns.length && size(turn) > budget)) break
    const fits = cutBytes(turn, budget)
    turns.unshift(fits)
    room -= size(fits) + 2
  }
  const left = omitted + state.turns.length - turns.length
  const note = left && size(omission(left)) + 2 <= room ? omission(left) : ""
  room -= note ? size(note) + 2 : 0
  const label = "The working agent's transcript, its last part (read-only, redacted):\n"
  const kept = tail && room > size(label) + 2 ? cutBytes(render(tail), Math.min(TRANSCRIPT_BYTES, room - size(label) - 2), true) : ""
  return [...head, kept ? `${label}${kept}` : "", note, ...turns, ask].filter(Boolean).join("\n\n")
}

function remember(state: ChatState, text: string, answer: string) {
  const human = cutBytes(text.replaceAll("\0", "\uFFFD"), PROMPT_BYTES)
  const chat = cutBytes(answer, PROMPT_BYTES - size(human))
  state.turns.push({ human, chat })
  state.bytes = (state.bytes ?? 0) + size(human) + size(chat)
  while (state.bytes > PROMPT_BYTES) {
    const oldest = state.turns.shift()!
    state.bytes -= size(oldest.human) + size(oldest.chat)
    state.omitted = (state.omitted ?? 0) + 1
  }
}

const SESSION = /^[A-Za-z0-9][A-Za-z0-9._:-]{0,127}$/
const UUID = /^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/i

/** Only a new run gets the seed. A resume names the chat's own session explicitly. */
export function chatTurn(input: ChatInput, state: ChatState, tail: string, text: string): ChatTurn {
  const family = harnessFamily(input.harness ?? "")
  if (!state.disabled && input.mode === "fork" && family === "claude" && input.session && SESSION.test(state.forked ?? input.session)) {
    const from = state.forked ?? input.session
    return {
      argv: [
        "claude",
        "-p",
        "--resume",
        from,
        ...(state.forked ? [] : ["--fork-session"]),
        "--output-format",
        "json",
        "--",
        cutBytes(claudePrompt(state.forked ? said(text) : `${CHAT_RULES}\n\n${said(text)}`), PROMPT_BYTES),
      ],
      json: true,
      ...(state.forked ? { id: state.forked } : {}),
    }
  }
  const headless = Object.hasOwn(HEADLESS, family) ? HEADLESS[family]! : (prompt: string) => [prompt]
  const saved = state.seededSession
  if (!state.disabled && saved && saved.family === family && SESSION.test(saved.id)) {
    const { id, family: adapter } = saved
    const question = cutBytes(said(text), PROMPT_BYTES)
    if (adapter === "grok") return { argv: ["grok", "--resume", id, "-p", question], json: false, adapter, id }
    if (adapter === "codex") {
      const argv = resumeArgv(headless(question), id, question)
      if (argv) return { argv: [...argv.slice(0, -1), "--", question], json: false, adapter, id }
    } else {
      const base = museResumeBase(headless(question), id)
      if (base) return { argv: [...base, question], json: false, adapter, id }
    }
  }
  const prompt = seededPrompt(input, tail, state, text)
  const argv = headless(prompt)
  if (state.disabled || saved) return { argv, json: false }
  if (family === "codex") return { argv, json: false, adapter: family }
  if (family === "grok" || family === "muse") {
    const id = randomUUID()
    if (id !== input.session?.toLowerCase()) {
      if (family === "grok") return { argv: ["grok", "-s", id, "-p", prompt], json: false, adapter: family, id }
      const first = museFirstRun(argv, () => id)
      if (first?.session === id) return { argv: first.command, json: false, adapter: family, id }
    }
  }
  return { argv, json: false }
}

/** Only the header precedes Codex's echo of the prompt and the model's output. */
export function codexHeaders(head: string, truncated: boolean): string[] {
  const lines = head.split(/\r?\n/)
  if (truncated) lines.pop()
  let start = 0
  for (const [at, line] of lines.entries()) {
    if (/^(assistant|codex|thinking|exec)$/.test(line) || line.startsWith(CHAT_RULES) || line.startsWith("Person:")) return []
    if (line !== "--------" && line !== "user") continue
    if (start === 0 && line === "--------" && /^OpenAI Codex(?: |$)/.test(lines[at - 1] ?? "")) {
      start = at + 1
      continue
    }
    const ids: string[] = []
    for (const field of lines.slice(start, at)) {
      if (!/^[a-z][a-z _-]*:/.test(field)) return []
      if (field.startsWith("session id:")) ids.push(field.startsWith("session id: ") ? field.slice("session id: ".length) : "")
    }
    return ids
  }
  return []
}

/** Clean the answer separately from the harness's report of its session. */
export function turnReply(turn: ChatTurn, stdout: string, headers: string[] = []): { reply: string; session: string | null } {
  let result = stdout
  let session = turn.id ?? null
  if (turn.json) {
    try {
      const parsed = JSON.parse(stdout) as { result?: unknown; session_id?: unknown }
      result = typeof parsed.result === "string" ? parsed.result : ""
      session = typeof parsed.session_id === "string" ? parsed.session_id : null
    } catch {
      return { reply: "", session: null }
    }
  } else if (turn.adapter === "codex") {
    session = headers.length === 1 && UUID.test(headers[0]!) ? headers[0]!.toLowerCase() : null
  }
  let reply = handbackOutput(result, false, Number.MAX_SAFE_INTEGER)
  for (const id of new Set([turn.id, session, ...headers])) {
    if (!id) continue
    if (UUID.test(id)) reply = reply.replace(new RegExp(id, "gi"), "[redacted]")
    else reply = reply.replaceAll(id, "[redacted]")
  }
  return { reply, session }
}

function finishTurn(state: ChatState, input: ChatInput, turn: ChatTurn, run: TurnResult): string {
  const { reply, session } = turnReply(turn, run.stdout, run.headers)
  const ok = run.code === 0 && !run.timedOut && !!reply.trim()
  const valid = ok && session && SESSION.test(session) && session.toLowerCase() !== input.session?.toLowerCase() && (!turn.id || session === turn.id)
  if (turn.json && valid) state.forked = session
  else if (turn.adapter && valid) state.seededSession = { family: turn.adapter, id: session }
  else {
    state.forked = null
    state.seededSession = null
    state.disabled = true
  }
  return ok ? cutBytes(reply.trim(), OBJ_TEXT_BYTES) : "The chat could not answer this turn."
}

/** the time of the event a seed is as of: its `at_seq` event in the seed's activity; null when the seed does not carry it */
export function seedTime(seed: string): number | null {
  try {
    const parsed = JSON.parse(seed) as { at_seq?: unknown; context?: { activity?: { seq?: unknown; at?: unknown }[] } }
    const event = parsed.context?.activity?.find((e) => e.seq === parsed.at_seq)
    const at = typeof event?.at === "string" ? Date.parse(event.at) : Number.NaN
    return Number.isFinite(at) ? at : null
  } catch {
    return null
  }
}

/** a transcript line's own time: the `timestamp` of a JSON line, as harness transcripts stamp their entries */
function lineStamp(line: string): number | null {
  if (!line.startsWith("{")) return null
  try {
    const stamp = (JSON.parse(line) as { timestamp?: unknown }).timestamp
    const at = typeof stamp === "string" ? Date.parse(stamp) : Number.NaN
    return Number.isFinite(at) ? at : null
  } catch {
    return null
  }
}

const CUT_CHUNK = 64 * 1024

/** where a transcript stood at `until`: the start of the first line stamped later, read from the end back to a line stamped no later */
function cutAt(fd: number, size: number, until: number): number {
  let cut = size
  let pos = size
  let carried = Buffer.alloc(0)
  while (pos > 0) {
    const start = Math.max(0, pos - CUT_CHUNK)
    const chunk = Buffer.alloc(pos - start)
    readSync(fd, chunk, 0, chunk.length, start)
    const buffer = Buffer.concat([chunk, carried])
    let end = buffer.length
    for (;;) {
      const newline = end > 0 ? buffer.lastIndexOf(0x0a, end - 1) : -1
      if (newline < 0 && start > 0) break
      const stamp = lineStamp(buffer.subarray(newline + 1, end).toString("utf8"))
      if (stamp !== null) {
        if (stamp <= until) return cut
        cut = start + newline + 1
      }
      if (newline < 0) return cut
      end = newline
    }
    carried = buffer.subarray(0, end)
    pos = start
  }
  return cut
}

/**
 * the transcript's last `bytes`, read without writing it, cleaned and redacted as a hand-back is; with `until`, a transcript whose lines
 * carry timestamps is cut before its first line stamped after that time
 */
export function transcriptTail(path: string | null, bytes = TRANSCRIPT_BYTES, until: number | null = null): string {
  if (!path) return ""
  let fd: number | undefined
  try {
    fd = openSync(path, "r")
    const size = fstatSync(fd).size
    const end = until === null ? size : cutAt(fd, size, until)
    const start = Math.max(0, end - bytes)
    const buffer = Buffer.alloc(end - start)
    readSync(fd, buffer, 0, buffer.length, start)
    return handbackOutput(buffer.toString("utf8"), start > 0, bytes)
  } catch {
    return ""
  } finally {
    if (fd !== undefined) closeSync(fd)
  }
}

/** why a launcher stops: the chat ended, its endpoint is gone, or its broker stayed away */
export type ChatExit = "ended" | "retired" | "broker_lost"

/** a refusal that means the chat or the launcher's endpoint is over, not a passing failure */
function over(error: unknown): boolean {
  return (
    error instanceof RelayError && (error.code === "not_found" || error.code === "invalid_params" || error.code === "unauthorized") && !brokerStopping(error)
  )
}

const KILL_GRACE_MS = 5_000
const WATCH_MS = 1_000
const HEADER_BYTES = 8192
type TurnResult = { stdout: string; headers: string[]; code: number | null; timedOut: boolean; aborted: boolean; error?: unknown }
/** how many watch ticks of a running turn pass between checks that the chat still runs */
const STATE_TICKS = 5

/**
 * stops a turn's harness and everything it started: its process group gets SIGTERM, then SIGKILL after a grace whether or not the group's
 * leader is gone, so a descendant that ignores SIGTERM goes too; resolves once the group is gone or the SIGKILL was sent
 */
export function stopTurn(child: ChildProcess, graceMs = KILL_GRACE_MS, env?: Record<string, string>): Promise<void> {
  if (process.platform === "win32" && child.pid && env && process.env.SystemRoot) {
    spawnSync(join(process.env.SystemRoot, "System32", "taskkill.exe"), ["/pid", String(child.pid), "/t", "/f"], { env, stdio: "ignore", timeout: 5000 })
  }
  const signal = (name: NodeJS.Signals) => {
    try {
      if (child.pid) process.kill(-child.pid, name)
    } catch {
      try {
        child.kill(name)
      } catch {}
    }
  }
  const gone = () => {
    if (!child.pid) return true
    try {
      process.kill(-child.pid, 0)
      return false
    } catch {
      return true
    }
  }
  signal("SIGTERM")
  return new Promise((resolve) => {
    const deadline = performance.now() + graceMs
    const check = setInterval(() => {
      if (!gone() && performance.now() < deadline) return
      clearInterval(check)
      if (!gone()) signal("SIGKILL")
      resolve()
    }, 50)
  })
}

function turnTimeout(expire: () => void) {
  const timer = setTimeout(expire, TURN_TIMEOUT_MS)
  return () => clearTimeout(timer)
}

type Running = { live: () => boolean; stop: (() => Promise<void>) | null }

async function runTurn(turn: ChatTurn, input: ChatInput, deps: ChatDeps, running: Running, abort: () => Promise<boolean>): Promise<TurnResult | string> {
  const harness = input.harness ?? ""
  const entry = sideChatProgram(harness)
  const name = `scp-${randomUUID()}`
  const expand = (value: string) => value.replaceAll("{name}", name)
  const additions = Object.fromEntries(Object.entries(entry?.env ?? {}).map(([key, value]) => [key, expand(value)]))
  const env = chatEnvironment(deps.env, input.chat, additions)
  const path = entry && whichOnPath(entry.program, env)
  const command = path && shimArgv([resolve(path)], env)
  const prefix = command && "argv" in command ? command.argv : null
  let interrupted: TurnResult | undefined
  const check = async (args: string[]) => {
    if (!prefix) return null
    const run = await runProcess([...prefix, ...args], env, "check", input, deps, running, abort)
    if (run.aborted) interrupted = run
    return run.code === 0 && !run.timedOut && !run.aborted ? run.stdout : null
  }
  const limits = sideChatLimits(harness, await check(["--version"]))
  if (interrupted) return interrupted
  if (typeof limits === "string") return limits
  const base = limits.flags.map(expand)
  const flags = limits.program === "codex" ? await codexChatFlags(base, check) : base
  if (interrupted) return interrupted
  if (!flags) return "Side chats are not available because Codex could not confirm that all MCP servers are off. Send the agent a normal message."
  const args = sideChatArgs(turn.argv, flags)
  if (limits.program === "claude") args[args.length - 1] = claudePrompt(args.at(-1)!)
  return runProcess([...prefix!, ...args], env, turn.adapter === "codex" ? "codex" : "turn", input, deps, running, abort)
}

/**
 * runs one turn's harness in its own process group, stopped when it outlives the turn timeout or when `abort` says the launcher is over;
 * `abort` is asked every second while the turn runs
 */
function runProcess(
  argv: string[],
  env: Record<string, string>,
  kind: "check" | "codex" | "turn",
  input: ChatInput,
  deps: ChatDeps,
  running: Running,
  abort: () => Promise<boolean>,
): Promise<TurnResult> {
  return new Promise((resolve) => {
    if (!running.live()) {
      resolve({ stdout: "", headers: [], code: null, timedOut: false, aborted: true })
      return
    }
    let stdout = ""
    let bytes = 0
    const head = kind === "codex" ? Buffer.alloc(HEADER_BYTES) : null
    let used = 0
    let truncated = false
    let timedOut = false
    let aborted = false
    let failure: { error: unknown } | undefined
    let stopping: Promise<void> | undefined
    const halt = () => {
      if (stopping) return stopping
      stopping = stopTurn(child, kind === "check" ? 0 : KILL_GRACE_MS, env)
      if (kind === "check") {
        child.stdout?.destroy()
        void stopping.then(() => done(null))
      }
      return stopping
    }
    let child: ChildProcess
    try {
      child = spawn(argv[0]!, argv.slice(1), {
        cwd: input.cwd ?? undefined,
        stdio: ["ignore", "pipe", head ? "pipe" : "ignore"],
        env,
        detached: true,
      })
    } catch {
      resolve({ stdout: "", headers: [], code: null, timedOut: false, aborted: false })
      return
    }
    running.stop = halt
    const timeout = kind === "check" ? (expire: () => void) => later(10_000, expire) : (deps.turnTimeout ?? turnTimeout)
    const cancelTimeout = timeout(() => {
      timedOut = true
      halt()
    })
    if (head)
      child.stderr?.on("data", (chunk: Buffer) => {
        const copied = chunk.copy(head, used)
        used += copied
        if (copied < chunk.length) truncated = true
      })
    let asking = false
    const watch = setInterval(() => {
      if (asking || aborted) return
      asking = true
      void abort()
        .then(
          (stop) => {
            if (stop && !settled && !aborted) {
              aborted = true
              halt()
            }
          },
          (error: unknown) => {
            if (settled) return
            failure = { error }
            aborted = true
            halt()
          },
        )
        .finally(() => {
          asking = false
        })
    }, WATCH_MS)
    child.stdout?.setEncoding("utf8").on("data", (chunk: string) => {
      if (kind === "check") bytes += Buffer.byteLength(chunk)
      if (bytes > 1024 * 1024) {
        timedOut = true
        halt()
        return
      }
      stdout += chunk
    })
    let settled = false
    const done = (code: number | null) => {
      if (settled) return
      settled = true
      cancelTimeout()
      clearInterval(watch)
      void (stopping ?? Promise.resolve()).then(() => {
        running.stop = null
        const headers = head ? codexHeaders(head.toString("utf8", 0, used), truncated) : []
        resolve({ stdout, headers, code, timedOut, aborted, ...(failure ? { error: failure.error } : {}) })
      })
    }
    child.on("error", () => done(null))
    child.on("close", (code) => done(code))
  })
}

/** `promise`'s value, or undefined once `ms` passed first; a value that comes after that goes to `late` */
function within<T>(promise: Promise<T>, ms: number, late: (value: T) => void): Promise<{ value: T } | undefined> {
  return new Promise((resolve, reject) => {
    let expired = false
    const timer = setTimeout(
      () => {
        expired = true
        resolve(undefined)
      },
      Math.max(0, ms),
    )
    promise.then(
      (value) => {
        clearTimeout(timer)
        if (expired) late(value)
        else resolve({ value })
      },
      (error: unknown) => {
        clearTimeout(timer)
        if (!expired) reject(error)
      },
    )
  })
}

export type ChatDeps = {
  /** a broker connection; throws BrokerUnavailable while there is none */
  connect: () => Promise<RelayClient>
  env: NodeJS.ProcessEnv
  now?: () => number
  sleep?: (ms: number) => Promise<void>
  after?: (ms: number, fn: () => void) => () => void
  turnTimeout?: typeof turnTimeout
  /** stop the running turn's harness and exit when the broker stops the launcher */
  signals?: boolean
  log?: (line: string) => void
}

const CONFIRM_MS = 60_000
const later = (ms: number, fn: () => void) => {
  const timer = setTimeout(fn, ms)
  return () => clearTimeout(timer)
}

/** Run one side chat. The confirmation deadline also covers a stalled broker request. */
export async function runChat(input: ChatInput, deps: ChatDeps): Promise<ChatExit> {
  const now = deps.now ?? (() => performance.now())
  const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)))
  const log = deps.log ?? ((line: string) => void process.stderr.write(`${line}\n`))
  let client!: RelayClient
  let stopped = false
  let deadline = Infinity
  let cancel: (() => void) | undefined
  let expire!: () => void
  const expired = new Promise<ChatExit>((resolve) => {
    expire = () => {
      if (stopped) return
      stopped = true
      if (client && !client.closed) void state("failed", "chat confirmation timed out").catch(() => {})
      resolve("broker_lost")
    }
  })
  const live = () => {
    if (now() >= deadline) expire()
    return !stopped
  }
  let finished = null as ChatExit | null
  const running: Running = { live: () => live() && !finished, stop: null }
  const renew = () => {
    deadline = now() + CONFIRM_MS
    cancel?.()
    cancel = (deps.after ?? later)(CONFIRM_MS, expire)
  }
  const stop = () => {
    stopped = true
    client?.close()
    void (running.stop?.() ?? Promise.resolve()).then(() => process.exit(0))
  }
  const signals = ["SIGTERM", "SIGINT", "SIGHUP"] as const
  const state = (s: "ready" | "failed", reason?: string) =>
    client.request<{ state?: string }>("obj_chat_state", { chat: input.chat, state: s, token: input.token, ...(reason ? { reason } : {}) })
  const fail = async (reason: string) => {
    await state("failed", reason.slice(0, 200)).catch(() => undefined)
    client.close()
    return "ended" as const
  }
  let resume: string | undefined
  const reconnect = async (): Promise<ChatExit | null> => {
    client.close()
    if (!resume) return "broker_lost"
    const until = Math.min(deadline, now() + RECONNECT_MS)
    while (!stopped && now() < until) {
      let next: RelayClient
      try {
        const connected = await within(deps.connect(), until - now(), (late) => late.close())
        if (!connected) return "broker_lost"
        next = connected.value
      } catch (error) {
        if (!(error instanceof BrokerUnavailable)) throw error
        await sleep(1000)
        continue
      }
      try {
        const resumed = await within(next.hello({ resume }), until - now(), () => undefined)
        if (!resumed || !live()) {
          next.close()
          return "broker_lost"
        }
      } catch (error) {
        next.close()
        if (over(error)) return "retired"
        await sleep(1000)
        continue
      }
      client = next
      return null
    }
    return "broker_lost"
  }
  /** whether `error` lost the connection: it closed, or its broker is stopping, which closes it */
  const gone = (error: unknown): boolean => {
    if (!brokerStopping(error)) return client.closed
    client.close()
    return true
  }
  let checking: Promise<ChatExit | null> | null = null
  const confirm = (): Promise<ChatExit | null> => {
    checking ??= (async (): Promise<ChatExit | null> => {
      let delay = 1000
      while (live()) {
        if (client.closed) {
          const exit = await reconnect()
          if (exit) return exit
        }
        try {
          const answer = await state("ready")
          if (!live()) break
          if (answer?.state === "ready") {
            renew()
            return null
          }
          if (["stop", "unknown", "ended", "failed"].includes(answer?.state ?? "")) return "ended"
        } catch (error) {
          if (over(error)) return "ended"
          if (gone(error)) {
            const exit = await reconnect()
            if (exit) return exit
            continue
          }
        }
        await sleep(Math.min(delay, Math.max(0, deadline - now())))
        delay = Math.min(delay * 2, 8000)
      }
      return "broker_lost"
    })().finally(() => {
      checking = null
    })
    return checking
  }
  /** whether the chat still runs: the server answers a repeated ready report with the chat's state, and anything but `ready`, or a refusal, means it is over */
  const chatRuns = async (): Promise<boolean> => {
    try {
      const reported = await state("ready")
      return reported.state === undefined || reported.state === "ready"
    } catch (error) {
      if (over(error)) return false
      if (!gone(error)) throw error
      return true
    }
  }
  /** the connection back, or why the launcher is over: a lost broker past the reconnect window, a retired endpoint, an ended chat */
  let lost: Promise<ChatExit | null> | null = null
  const recover = (): Promise<ChatExit | null> => {
    if (input.chat_sync) return confirm()
    lost ??= (async () => {
      const exit = await reconnect()
      if (exit) return exit
      return (await chatRuns()) ? null : "ended"
    })().finally(() => {
      lost = null
    })
    return lost
  }
  const serve = async (): Promise<ChatExit> => {
    client = await deps.connect()
    if (!live()) {
      client.close()
      return "broker_lost"
    }
    try {
      const hello = await client.hello({
        claim: {
          handle: input.endpoint,
          exact: true,
          harness: "obj-chat",
          labels: { obj_chat: input.chat },
          in: ["kind:human"],
          out: ["kind:human"],
          ...(input.cwd ? { cwd: input.cwd } : {}),
        },
      })
      resume = hello.token
    } catch (error) {
      return fail(error instanceof Error ? error.message : String(error))
    }
    if (input.chat_sync) {
      const exit = await confirm()
      if (exit) return exit
    } else {
      try {
        await state("ready")
      } catch (error) {
        client.close()
        if (!brokerStopping(error)) return "ended"
        const exit = await recover()
        if (exit) return exit
      }
    }
    const tail = input.mode === "seeded" ? transcriptTail(input.transcript, TRANSCRIPT_BYTES, seedTime(input.seed)) : ""
    const turns: ChatState = { forked: null, seededSession: null, turns: [] }
    const thread = `chat:${input.chat}`
    let after: number | undefined
    for (;;) {
      let messages: Envelope[]
      let next: number | undefined
      try {
        const page = await client.request<{ messages?: Envelope[]; next?: number }>("inbox", {
          ...(after !== undefined ? { after } : {}),
          wait_s: INBOX_WAIT_S,
        })
        messages = page.messages ?? []
        next = page.next
      } catch (error) {
        if (gone(error)) {
          const exit = await recover()
          if (exit) return exit
          continue
        }
        if (over(error)) return "retired"
        if (!input.chat_sync) throw error
        await sleep(Math.min(1000, Math.max(0, deadline - now())))
        if (!live()) return "broker_lost"
        continue
      }
      for (const message of messages) {
        if (typeof message.seq === "number" && after !== undefined && message.seq <= after) continue
        const text = message.body?.text ?? ""
        const onThread = message.thread === thread && text.trim() !== ""
        const tagged = message.obj?.type === "chat" && message.obj.chat === input.chat
        if (onThread && !tagged) log(`obj-chat ${input.chat}: message ${message.id} on the chat's thread is not a turn the server sent, ignored`)
        if (onThread && tagged) {
          if (input.chat_sync) {
            const exit = await confirm()
            if (exit || !live()) return exit ?? "broker_lost"
          }
          const turn = chatTurn(input, turns, tail, text)
          let ticks = 0
          const run = await runTurn(turn, input, deps, running, async () => {
            if (input.chat_sync) {
              if (!client.closed && ++ticks % STATE_TICKS !== 0) return false
              finished = await confirm()
              return finished !== null
            }
            if (!client.closed) {
              if (++ticks % STATE_TICKS !== 0 || (await chatRuns().catch(() => true))) return false
              finished = "ended"
              return true
            }
            finished = await recover()
            return finished !== null
          })
          if (typeof run !== "string" && run.error !== undefined) throw run.error
          if (finished) return finished
          if (stopped || (typeof run !== "string" && run.aborted)) return "ended"
          const answer = typeof run === "string" ? run : finishTurn(turns, input, turn, run)
          if (typeof run === "string") log(answer)
          else remember(turns, text, answer)
          const prepared = { chat: input.chat, text: answer, client_id: `${input.chat}:${message.id}` }
          for (;;) {
            if (input.chat_sync) {
              if (checking) {
                const exit = await checking
                if (exit) return exit
              }
              const exit = await confirm()
              if (exit || !live()) return exit ?? "broker_lost"
            }
            try {
              await client.request("obj_chat_reply", prepared)
              break
            } catch (error) {
              if (stopped || over(error)) return "ended"
              if (input.chat_sync) {
                if (!gone(error)) await sleep(1000)
                continue
              }
              if (!gone(error)) throw error
              const exit = await recover()
              if (exit) return exit
            }
          }
        }
        if (typeof message.seq === "number") {
          await client.request("ack", { seqs: [message.seq] }).catch(() => undefined)
          after = message.seq
        }
      }
      if (typeof next === "number" && (after === undefined || next > after)) after = next
      if (client.closed) {
        const exit = await recover()
        if (exit) return exit
        continue
      }
      if (input.chat_sync) {
        const exit = await confirm()
        if (exit) return exit
      } else if (!(await chatRuns())) return "ended"
    }
  }
  if (deps.signals) for (const signal of signals) process.once(signal, stop)
  if (input.chat_sync) renew()
  try {
    return await Promise.race([serve(), expired])
  } finally {
    stopped = true
    cancel?.()
    client?.close()
    await running.stop?.()
    if (deps.signals) for (const signal of signals) process.off(signal, stop)
  }
}

/** `swarm obj-chat`: the side-chat launcher a broker starts with one JSON line on stdin; it exits by itself when the chat is over */
export async function objChatCommand(env: NodeJS.ProcessEnv = process.env): Promise<number> {
  const line = (await readAll(process.stdin)).split("\n")[0] ?? ""
  const input = chatInput(line)
  const dir = relayDir(env)
  const exit = await runChat(input, { connect: () => connectBroker(dir, undefined, 5_000), env, signals: true })
  return exit === "broker_lost" ? 1 : 0
}
