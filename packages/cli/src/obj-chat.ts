import { type ChildProcess, spawn } from "node:child_process"
import { closeSync, fstatSync, openSync, readSync } from "node:fs"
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
}

/** what the launcher keeps between turns: the fork's own session, and the turns so far for a seeded chat */
export type ChatState = { forked: string | null; turns: { human: string; chat: string }[] }

export type ChatTurn = { argv: string[]; json: boolean }

export const TRANSCRIPT_BYTES = 64 * 1024
const TURN_TIMEOUT_MS = 15 * 60_000
const INBOX_WAIT_S = 20
/** how long the launcher tries to get its broker back before it exits */
export const RECONNECT_MS = 60_000

/** the headless prompt form of each harness a seeded chat runs */
const HEADLESS: Record<string, (prompt: string) => string[]> = {
  claude: (prompt) => ["claude", "-p", prompt],
  codex: (prompt) => ["codex", "exec", "--skip-git-repo-check", prompt],
  agy: (prompt) => ["agy", "-p", prompt],
  grok: (prompt) => ["grok", "-p", prompt],
  pi: (prompt) => ["pi", "-p", prompt],
  opencode: (prompt) => ["opencode", "run", prompt],
  muse: (prompt) => ["muse", "exec", prompt],
}

/** the harness family a harness name or label belongs to */
export function harnessFamily(harness: string): string {
  if (harness === "claude-code" || harness.startsWith("claude")) return "claude"
  return harness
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
export function chatEnvironment(env: NodeJS.ProcessEnv, chat: string): Record<string, string> {
  const { SCP_OBJ_CHAT_REMOTE_PEEK: _consent, ...parent } = env
  return { ...spawnEnvironment(parent, {}, undefined), SCP_OBJ_CHAT: chat }
}

/** the most a seeded chat's prompt holds: one process argument, under the smallest per-argument limit of the systems it runs on */
export const PROMPT_BYTES = 120 * 1024
const CONTEXT_BYTES = 24 * 1024

const size = (text: string) => Buffer.byteLength(text, "utf8")

/**
 * Keep the rules, decision context, digest and question within {@link PROMPT_BYTES}.
 * Newer chat turns take priority over older ones and the transcript fills the remaining space.
 */
export function seededPrompt(input: ChatInput, tail: string, state: ChatState, text: string): string {
  const context = cutBytes(seedText(input.seed), CONTEXT_BYTES)
  const head = [CHAT_RULES, context ? `Context:\n${context}` : ""].filter(Boolean)
  if (input.peek_digest) head.push(`The working agent's earlier turns (quoted, read-only, redacted):\n${JSON.stringify(input.peek_digest.turns)}`)
  const available = PROMPT_BYTES - size(head.join("\n\n")) - 2
  const ask = cutBytes(`Person: ${text}`, available)
  let room = available - size(ask)
  const omission = (n: number) => (n ? `(${n} earlier turns of this chat are left out.)` : "")
  const turns: string[] = []
  for (let at = state.turns.length - 1; at >= 0; at--) {
    const turn = `Person: ${state.turns[at]!.human}\n\nYou: ${state.turns[at]!.chat}`
    const budget = room - 2 - (at ? size(omission(at)) + 2 : 0)
    if (budget <= 0 || (turns.length && size(turn) > budget)) break
    const fits = cutBytes(turn, budget)
    turns.unshift(fits)
    room -= size(fits) + 2
  }
  const left = state.turns.length - turns.length
  const note = left && size(omission(left)) + 2 <= room ? omission(left) : ""
  room -= note ? size(note) + 2 : 0
  const label = "The working agent's transcript, its last part (read-only, redacted):\n"
  const kept = tail && room > size(label) + 2 ? cutBytes(tail, Math.min(TRANSCRIPT_BYTES, room - size(label) - 2), true) : ""
  return [...head, kept ? `${label}${kept}` : "", note, ...turns, ask].filter(Boolean).join("\n\n")
}

/**
 * one turn's harness command. Claude forks the agent's session once (`--resume <session> --fork-session`) and then resumes the fork. Every
 * other harness runs a fresh headless session seeded with the context, the transcript's tail and the turns so far.
 */
export function chatTurn(input: ChatInput, state: ChatState, tail: string, text: string): ChatTurn {
  const family = harnessFamily(input.harness ?? "")
  if (input.mode === "fork" && family === "claude") {
    const from = state.forked ?? input.session!
    return {
      argv: [
        "claude",
        "-p",
        "--resume",
        from,
        ...(state.forked ? [] : ["--fork-session"]),
        "--output-format",
        "json",
        state.forked ? text : `${CHAT_RULES}\n\n${text}`,
      ],
      json: true,
    }
  }
  const headless = HEADLESS[family] ?? ((prompt: string) => [input.harness ?? family, "-p", prompt])
  return { argv: headless(seededPrompt(input, tail, state, text)), json: false }
}

/** a turn's reply, cleaned and redacted on this machine as a hand-back is, and, for a fork, its session id */
export function turnReply(turn: ChatTurn, stdout: string): { reply: string; session: string | null } {
  if (!turn.json) return { reply: handbackOutput(stdout, false, Number.MAX_SAFE_INTEGER), session: null }
  try {
    const parsed = JSON.parse(stdout) as { result?: unknown; session_id?: unknown }
    return {
      reply: typeof parsed.result === "string" ? handbackOutput(parsed.result, false, Number.MAX_SAFE_INTEGER) : "",
      session: typeof parsed.session_id === "string" ? parsed.session_id : null,
    }
  } catch {
    return { reply: handbackOutput(stdout, false, Number.MAX_SAFE_INTEGER), session: null }
  }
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
/** how many watch ticks of a running turn pass between checks that the chat still runs */
const STATE_TICKS = 5

/**
 * stops a turn's harness and everything it started: its process group gets SIGTERM, then SIGKILL after a grace whether or not the group's
 * leader is gone, so a descendant that ignores SIGTERM goes too; resolves once the group is gone or the SIGKILL was sent
 */
export function stopTurn(child: ChildProcess, graceMs = KILL_GRACE_MS): Promise<void> {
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
    const deadline = Date.now() + graceMs
    const check = setInterval(() => {
      if (!gone() && Date.now() < deadline) return
      clearInterval(check)
      if (!gone()) signal("SIGKILL")
      resolve()
    }, 50)
  })
}

/**
 * runs one turn's harness in its own process group, stopped when it outlives the turn timeout or when `abort` says the launcher is over;
 * `abort` is asked every second while the turn runs
 */
function runTurn(
  turn: ChatTurn,
  input: ChatInput,
  env: NodeJS.ProcessEnv,
  running: { child: ChildProcess | null },
  abort: () => Promise<boolean>,
): Promise<{ stdout: string; code: number | null; aborted: boolean; error?: unknown }> {
  return new Promise((resolve) => {
    let stdout = ""
    let aborted = false
    let failure: { error: unknown } | undefined
    let stopping: Promise<void> | undefined
    const halt = () => {
      stopping ??= stopTurn(child)
    }
    const child = spawn(turn.argv[0]!, turn.argv.slice(1), {
      cwd: input.cwd ?? undefined,
      stdio: ["ignore", "pipe", "ignore"],
      env: chatEnvironment(env, input.chat),
      detached: true,
    })
    running.child = child
    const timer = setTimeout(halt, TURN_TIMEOUT_MS)
    let asking = false
    const watch = setInterval(() => {
      if (asking || aborted) return
      asking = true
      void abort()
        .then(
          (stop) => {
            if (stop && !aborted) {
              aborted = true
              halt()
            }
          },
          (error: unknown) => {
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
      stdout += chunk
    })
    let settled = false
    const done = (code: number | null) => {
      if (settled) return
      settled = true
      clearTimeout(timer)
      clearInterval(watch)
      void (stopping ?? Promise.resolve()).then(() => {
        running.child = null
        resolve({ stdout, code, aborted, ...(failure ? { error: failure.error } : {}) })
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
  /** stop the running turn's harness and exit when the broker stops the launcher */
  signals?: boolean
  log?: (line: string) => void
}

/**
 * runs a side chat until it is over: claims the chat's endpoint, reports ready with the launch credential, then answers each human turn on
 * the chat's thread with one harness run, reported as `obj_chat_reply`. It stops when the chat ends (a reply or state report says so), when
 * its endpoint is retired (the broker refuses it), and when its broker stays unreachable for {@link RECONNECT_MS}.
 */
export async function runChat(input: ChatInput, deps: ChatDeps): Promise<ChatExit> {
  const now = deps.now ?? Date.now
  const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)))
  const log = deps.log ?? ((line: string) => void process.stderr.write(`${line}\n`))
  let client = await deps.connect()
  const state = (s: "ready" | "failed", reason?: string) =>
    client.request<{ state?: string }>("obj_chat_state", { chat: input.chat, state: s, token: input.token, ...(reason ? { reason } : {}) })
  const fail = async (reason: string) => {
    await state("failed", reason.slice(0, 200)).catch(() => undefined)
    client.close()
    return "ended" as const
  }
  if (!input.harness) return fail("the agent's harness is not known")
  let resume: string | undefined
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
  let lostAtStart = false
  try {
    await state("ready")
  } catch (error) {
    client.close()
    if (!brokerStopping(error)) return "ended"
    lostAtStart = true
  }
  const reconnect = async (): Promise<ChatExit | null> => {
    client.close()
    if (!resume) return "broker_lost"
    const deadline = now() + RECONNECT_MS
    while (now() < deadline) {
      let next: RelayClient
      try {
        const connected = await within(deps.connect(), deadline - now(), (late) => late.close())
        if (!connected) return "broker_lost"
        next = connected.value
      } catch (error) {
        if (!(error instanceof BrokerUnavailable)) throw error
        await sleep(1000)
        continue
      }
      try {
        const resumed = await within(next.hello({ resume }), deadline - now(), () => undefined)
        if (!resumed) {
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
  const tail = input.mode === "seeded" ? transcriptTail(input.transcript, TRANSCRIPT_BYTES, seedTime(input.seed)) : ""
  const turns: ChatState = { forked: null, turns: [] }
  const running: { child: ChildProcess | null } = { child: null }
  const thread = `chat:${input.chat}`
  const stop = () => {
    client.close()
    const child = running.child
    void (child ? stopTurn(child) : Promise.resolve()).then(() => process.exit(0))
  }
  if (deps.signals) for (const signal of ["SIGTERM", "SIGINT", "SIGHUP"] as const) process.once(signal, stop)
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
    lost ??= (async () => {
      const exit = await reconnect()
      if (exit) return exit
      return (await chatRuns()) ? null : "ended"
    })().finally(() => {
      lost = null
    })
    return lost
  }
  if (lostAtStart) {
    const exit = await recover()
    if (exit) return exit
  }
  let finished = null as ChatExit | null
  /** a reply whose sending the connection lost, kept for the turn's message until it is sent */
  let pending: { seq: number | undefined; text: string } | null = null
  let after: number | undefined
  try {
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
        throw error
      }
      let handled = true
      for (const message of messages) {
        const text = message.body?.text ?? ""
        const turn = message.thread === thread && text.trim() !== ""
        const tagged = message.obj?.type === "chat" && message.obj.chat === input.chat
        if (turn && !tagged) log(`obj-chat ${input.chat}: message ${message.id} on the chat's thread is not a turn the server sent, ignored`)
        if (turn && tagged) {
          let answer: string | null = pending && pending.seq === message.seq ? pending.text : null
          if (answer === null) {
            const turn = chatTurn(input, turns, tail, text)
            let ticks = 0
            const run = await runTurn(turn, input, deps.env, running, async () => {
              if (!client.closed) return ++ticks % STATE_TICKS === 0 && !(await chatRuns().catch(() => true))
              finished = await recover()
              return finished !== null
            })
            if (run.error !== undefined) throw run.error
            if (finished) return finished
            if (run.aborted) return "ended"
            const { reply, session } = turnReply(turn, run.stdout)
            if (session) turns.forked = session
            answer = cutBytes(reply.trim() || `the ${input.harness} turn ended with no reply (exit ${run.code ?? "signal"})`, OBJ_TEXT_BYTES)
            turns.turns.push({ human: text, chat: answer })
          }
          try {
            await client.request("obj_chat_reply", { chat: input.chat, text: answer, client_id: `${input.chat}:${message.id}` })
            pending = null
          } catch (error) {
            if (over(error)) return "ended"
            if (!gone(error)) throw error
            pending = { seq: message.seq, text: answer }
            handled = false
            break
          }
        }
        if (typeof message.seq === "number") {
          await client.request("ack", { seqs: [message.seq] }).catch(() => undefined)
          after = message.seq
        }
      }
      if (handled && typeof next === "number") after = next
      if (!handled || client.closed) {
        const exit = await recover()
        if (exit) return exit
        continue
      }
      if (!(await chatRuns())) return "ended"
    }
  } finally {
    client.close()
    if (running.child) await stopTurn(running.child)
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
