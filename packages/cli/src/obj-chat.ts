import { type ChildProcess, spawn } from "node:child_process"
import { closeSync, fstatSync, openSync, readSync } from "node:fs"
import { text as readAll } from "node:stream/consumers"
import { BrokerUnavailable, connectBroker, type RelayClient, relayDir } from "@scp-dev/broker"
import { CLI_NAME, type Envelope, handbackOutput, objContextText, RelayError } from "@scp-dev/core"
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

/** the stdin line checked: a chat event with its id, endpoint and launch credential; a fork falls back to seeded where the launcher has none */
export function chatInput(line: string): ChatInput {
  let parsed: Record<string, unknown>
  try {
    parsed = JSON.parse(line) as Record<string, unknown>
  } catch {
    throw new RelayUsage(USAGE)
  }
  const text = (key: string) => (typeof parsed[key] === "string" && parsed[key] ? (parsed[key] as string) : null)
  if (parsed.scp !== 1 || parsed.event !== "chat" || !text("chat") || !text("endpoint") || !text("token")) throw new RelayUsage(USAGE)
  const harness = text("harness")
  const session = text("session")
  const native = harness !== null && forks(harness) && session !== null
  const mode = parsed.mode === "seeded" || !native ? "seeded" : "fork"
  return {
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
  return { ...spawnEnvironment(env, {}, undefined), SCP_OBJ_CHAT: chat }
}

/** a seeded chat's prompt: the rules, the item's context as of the decision, the transcript's tail, the turns so far and the new question */
export function seededPrompt(input: ChatInput, tail: string, state: ChatState, text: string): string {
  const context = seedText(input.seed)
  const parts = [
    CHAT_RULES,
    context ? `Context:\n${context}` : "",
    tail ? `The working agent's transcript, its last part (read-only, redacted):\n${tail}` : "",
    ...state.turns.map((turn) => `Person: ${turn.human}\n\nYou: ${turn.chat}`),
    `Person: ${text}`,
  ]
  return parts.filter(Boolean).join("\n\n")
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

/** a turn's reply and, for a fork, its session id */
export function turnReply(turn: ChatTurn, stdout: string): { reply: string; session: string | null } {
  if (!turn.json) return { reply: handbackOutput(stdout, false, Number.MAX_SAFE_INTEGER), session: null }
  try {
    const parsed = JSON.parse(stdout) as { result?: unknown; session_id?: unknown }
    return {
      reply: typeof parsed.result === "string" ? parsed.result : "",
      session: typeof parsed.session_id === "string" ? parsed.session_id : null,
    }
  } catch {
    return { reply: handbackOutput(stdout, false, Number.MAX_SAFE_INTEGER), session: null }
  }
}

/** the transcript's last `bytes`, read without writing it, cleaned and redacted as a hand-back is */
export function transcriptTail(path: string | null, bytes = TRANSCRIPT_BYTES): string {
  if (!path) return ""
  let fd: number | undefined
  try {
    fd = openSync(path, "r")
    const size = fstatSync(fd).size
    const start = Math.max(0, size - bytes)
    const buffer = Buffer.alloc(size - start)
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

/** the refusal a stopping broker gives its pending requests (SPEC section 5.1): the connection is going, the endpoint is not */
function stopping(error: unknown): boolean {
  return error instanceof RelayError && error.code === "unauthorized" && error.message === "the relay broker is stopping"
}

/** a refusal that means the chat or the launcher's endpoint is over, not a passing failure */
function over(error: unknown): boolean {
  return error instanceof RelayError && (error.code === "not_found" || error.code === "invalid_params" || error.code === "unauthorized") && !stopping(error)
}

const KILL_GRACE_MS = 5_000
const WATCH_MS = 1_000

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

export type ChatDeps = {
  /** a broker connection; throws BrokerUnavailable while there is none */
  connect: () => Promise<RelayClient>
  env: NodeJS.ProcessEnv
  now?: () => number
  sleep?: (ms: number) => Promise<void>
  /** stop the running turn's harness and exit when the broker stops the launcher */
  signals?: boolean
}

/**
 * runs a side chat until it is over: claims the chat's endpoint, reports ready with the launch credential, then answers each human turn on
 * the chat's thread with one harness run, reported as `obj_chat_reply`. It stops when the chat ends (a reply or state report says so), when
 * its endpoint is retired (the broker refuses it), and when its broker stays unreachable for {@link RECONNECT_MS}.
 */
export async function runChat(input: ChatInput, deps: ChatDeps): Promise<ChatExit> {
  const now = deps.now ?? Date.now
  const sleep = deps.sleep ?? ((ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms)))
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
    if (!stopping(error)) return "ended"
    lostAtStart = true
  }
  const reconnect = async (): Promise<ChatExit | null> => {
    client.close()
    if (!resume) return "broker_lost"
    const deadline = now() + RECONNECT_MS
    while (now() < deadline) {
      let next: RelayClient
      try {
        next = await deps.connect()
      } catch (error) {
        if (!(error instanceof BrokerUnavailable)) throw error
        await sleep(1000)
        continue
      }
      try {
        await next.hello({ resume })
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
    if (!stopping(error)) return client.closed
    client.close()
    return true
  }
  const tail = input.mode === "seeded" ? transcriptTail(input.transcript) : ""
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
        if (message.thread === thread && text.trim()) {
          let answer: string | null = pending && pending.seq === message.seq ? pending.text : null
          if (answer === null) {
            const turn = chatTurn(input, turns, tail, text)
            const run = await runTurn(turn, input, deps.env, running, async () => {
              if (!client.closed) return false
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
