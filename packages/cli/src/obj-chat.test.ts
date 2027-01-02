import { describe, expect, test } from "bun:test"
import { spawn, spawnSync } from "node:child_process"
import { existsSync, mkdtempSync, readFileSync, rmSync, statSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { RelayUsage } from "./common"
import { harnessPath } from "./test-setup"
import { launch as launchChat, versions } from "./testing/side-chat"
import { sideChatProgram } from "./side-chat-limits"
import { membership } from "./session"
import { BrokerUnavailable } from "@scp-dev/broker"
import { RelayError } from "@scp-dev/core"
import {
  CHAT_RULES,
  type ChatDeps,
  chatEnvironment,
  chatInput,
  type ChatState,
  chatTurn,
  codexHeaders,
  RECONNECT_MS,
  PROMPT_BYTES,
  runChat,
  seededPrompt,
  seedText,
  seedTime,
  stopTurn,
  transcriptTail,
  turnReply,
} from "./obj-chat"

/** whether a process is gone within a few seconds: no such pid, or a zombie its new parent has not reaped yet */
async function gone(pid: number): Promise<boolean> {
  for (let i = 0; i < 150; i++) {
    try {
      process.kill(pid, 0)
    } catch {
      return true
    }
    if (
      spawnSync("ps", ["-o", "stat=", "-p", String(pid)])
        .stdout.toString()
        .trim()
        .startsWith("Z")
    )
      return true
    await Bun.sleep(20)
  }
  return false
}

const line = (fields: Record<string, unknown>) =>
  JSON.stringify({ scp: 1, event: "chat", chat: "chat_0123456789abcdef", endpoint: "chat-abcdef", token: "tok", ...fields })

function fakePi(dir: string, script: string) {
  writeFileSync(join(dir, "pi"), `#!/bin/sh\nif [ "$1" = --version ]; then echo ${versions.pi}; exit; fi\nfor prompt do :; done\n${script}`, { mode: 0o755 })
  return { PATH: harnessPath(dir) }
}

const turnTag = { space: "local/scp", item: "obj_1", seq: 1, type: "chat", chat: "chat_0123456789abcdef" }

describe("the side-chat launcher", () => {
  test("its stdin line names the chat, its endpoint and token; a fork needs claude and a session, else it runs seeded", () => {
    expect(chatInput(line({ harness: "claude-code", session: "s1", mode: "fork" }))).toMatchObject({ mode: "fork", endpoint: "chat-abcdef", token: "tok" })
    expect(chatInput(line({ harness: "claude-code", session: "s1", mode: "seeded" })).mode).toBe("seeded")
    expect(chatInput(line({ harness: "codex", session: "s1", mode: "fork" })).mode).toBe("seeded")
    expect(chatInput(line({ harness: "grok", session: "s1", mode: "fork" })).mode).toBe("seeded")
    expect(chatInput(line({ harness: "claude-code", mode: "fork" })).mode).toBe("seeded")
    expect(() => chatInput(JSON.stringify({ scp: 1, event: "chat", chat: "c", endpoint: "chat-abcdef" }))).toThrow(RelayUsage)
    expect(() => chatInput("{}")).toThrow(RelayUsage)
  })

  test("a seed of the server's context reads as text, as of the decision", () => {
    const context = {
      item: { short_id: "SCP-1", title: "pick a token", kind: "issue", state: "blocked", body: "the brief" },
      question: { text: "which token?", kind: "question", by: "ep_w" },
      last_update: { kind: "handback", text: "blocked: no token", by: "ep_w" },
      principals: { ep_w: { address: "local/w" } },
    }
    const text = seedText(JSON.stringify({ context, at_seq: 4 }))
    for (const part of ["SCP-1 pick a token (issue, blocked)", "open question from local/w: which token?", "blocked: no token", "the brief"])
      expect(text).toContain(part)
    expect(seedText("plain words")).toBe("plain words")
  })

  test("claude forks the agent's session once, then resumes the fork", () => {
    const input = chatInput(line({ harness: "claude-code", session: "orig", mode: "fork" }))
    const state: ChatState = { forked: null, turns: [] }
    const first = chatTurn(input, state, "", "why this way?")
    expect(first.argv).toEqual([
      "claude",
      "-p",
      "--resume",
      "orig",
      "--fork-session",
      "--output-format",
      "json",
      "--",
      `${CHAT_RULES}\n\nPerson: why this way?`,
    ])
    const { reply, session } = turnReply(first, JSON.stringify({ result: "because", session_id: "fork1" }))
    expect([reply, session]).toEqual(["because", "fork1"])
    state.forked = session
    state.turns.push({ human: "why this way?", chat: reply })
    expect(chatTurn(input, state, "", "and then?").argv).toEqual(["claude", "-p", "--resume", "fork1", "--output-format", "json", "--", "Person: and then?"])
  })

  test("a fork's JSON reply is redacted before it leaves the machine", () => {
    const input = chatInput(line({ harness: "claude-code", session: "orig", mode: "fork" }))
    const turn = chatTurn(input, { forked: null, turns: [] }, "", "which key?")
    const key = `sk-ant-api03-${"a".repeat(90)}`
    const { reply, session } = turnReply(turn, JSON.stringify({ result: `the key is ${key}`, session_id: "fork1" }))
    expect(reply).toStartWith("the key is ")
    expect(reply).not.toContain("a".repeat(90))
    expect(session).toBe("fork1")
  })

  test("a chat's harness runs without the launcher's relay identity and marked off the relay", () => {
    const env = chatEnvironment({ PATH: "/bin", SCP_NAME: "chat-abcdef", SCP_GRANT: "krt_x", HOME: "/h", SCP_OBJ_CHAT_REMOTE_PEEK: "1" }, "chat_1")
    expect(env).toEqual({ PATH: "/bin", HOME: "/h", SCP_OBJ_CHAT: "chat_1" })
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-relay-"))
    expect(membership({ HOME: dir, SCP_OBJ_CHAT: "chat_1" }, "pid:1:x", dir)).toEqual({ dark: "a side chat's harness stays off the relay" })
    expect(membership({ HOME: dir }, "pid:1:x", dir)).toEqual({})
  })

  test("other harnesses run seeded: the context, the transcript's tail and the turns so far", () => {
    const input = chatInput(line({ harness: "codex", seed: "SCP-1 blocked: which token?" }))
    const state: ChatState = { forked: null, turns: [{ human: "a?", chat: "b." }] }
    const turn = chatTurn(input, state, "TAIL", "c?")
    expect(turn.argv.slice(0, 4)).toEqual(["codex", "exec", "--skip-git-repo-check", "--"])
    const prompt = turn.argv[4]!
    for (const part of ["SCP-1 blocked: which token?", "TAIL", "Person: a?\n\nYou: b.", "Person: c?"]) expect(prompt).toContain(part)
  })

  const at = "2024-12-01T10:00:00.000Z"
  const event = { seq: 4, item: "obj_1", at }
  const seed = (activity: unknown[] = [event]) => JSON.stringify({ at_seq: 4, context: { item: { id: event.item, title: "decision context" }, activity } })
  const launch = { harness: "codex", mode: "seeded", item: event.item, at_seq: 4, seed: seed() }
  const turn = { role: "user", at, text: 'local decision\n"quoted" 🐝' }
  const digest = { at_seq: 4, at, turns: [turn] }

  test("only Claude Code gets full-width at signs throughout the prompt", async () => {
    const item = { id: event.item, title: "title@host", body: "body@host" }
    const fields = {
      item: item.id,
      at_seq: 4,
      mode: "seeded",
      seed: JSON.stringify({ at_seq: 4, context: { item, activity: [event] } }),
      peek_digest: { ...digest, turns: [{ ...turn, text: "digest@host" }] },
    }
    for (const harness of ["claude-desktop", "pi"]) {
      const { argv, replies } = await conversation(harness, [{ out: "answer@host" }, {}], fields, ["earlier@host", "name@host"])
      const prompt = argv[1]!.at(-1)!
      const sign = harness === "pi" ? "@" : "＠"
      for (const name of ["title", "body", "digest", "earlier", "answer", "name"]) expect(prompt).toContain(`${name}${sign}host`)
      expect(prompt).not.toContain(harness === "pi" ? "＠" : "@")
      expect(replies[0]).toBe("answer@host")
    }
  })

  test("Claude Code counts full-width at signs before fitting the context, history and question", async () => {
    const seed = "@".repeat(24 * 1024)
    const question = `${"@".repeat(30_000)} why?`
    for (const harness of ["claude-code", "pi"]) {
      const { argv } = await conversation(harness, [{}, {}], { mode: "seeded", seed }, [question, question])
      for (const [i, args] of argv.entries()) {
        const prompt = args.at(-1)!
        expect(Buffer.byteLength(prompt)).toBeLessThanOrEqual(PROMPT_BYTES)
        if (harness === "pi") {
          const history = i ? `Person: ${question}\n\nYou: answer\n\n` : ""
          expect(prompt).toBe(`${CHAT_RULES}\n\nContext:\n${seed}\n\n${history}Person: ${question}`)
        } else {
          expect(prompt).toEndWith(`Person: ${question.replaceAll("@", "＠")}`)
          expect(prompt.split("Person: ")).toHaveLength(i + 2)
        }
      }
    }
  })

  test("Claude Code fits a question of full-width at signs into a fork and its resume", async () => {
    const reply = { out: JSON.stringify({ result: "answer", session_id: fresh }) }
    const question = "@".repeat(45_000)
    const { argv } = await conversation("claude-code", [reply, reply], { mode: "fork" }, [question, question])
    for (const [i, args] of argv.entries()) {
      const prefix = i ? "Person: " : `${CHAT_RULES}\n\nPerson: `
      const prompt = args.at(-1)!
      expect(Buffer.byteLength(prompt)).toBeLessThanOrEqual(PROMPT_BYTES)
      expect(prompt).toBe(prefix + "＠".repeat(Math.floor((PROMPT_BYTES - Buffer.byteLength(prefix)) / 3)))
    }
  })

  test("a seeded prompt quotes the digest between context and tail and keeps it when rebuilding", () => {
    const input = chatInput(line({ ...launch, peek_digest: digest }))
    const first = seededPrompt(input, "TAIL", { forked: null, turns: [] }, "ask")
    expect(first).toContain(JSON.stringify(turn.text))
    expect(first).toContain("decision context")
    expect(first.indexOf("decision context")).toBeLessThan(first.indexOf("local decision"))
    expect(first.indexOf("local decision")).toBeLessThan(first.indexOf("TAIL"))
    const turns = Array.from({ length: 10 }, (_, n) => ({ human: `question ${n}`, chat: "🐝".repeat(16_384) }))
    const prompt = seededPrompt(input, "TAIL".repeat(20_000), { forked: null, turns }, "last?".repeat(3200))
    expect(prompt.split("local decision")).toHaveLength(2)
    expect(prompt).toContain("question 9")
    expect(prompt).not.toContain("question 8")
    expect(prompt).toContain("9 earlier turns")
    expect(prompt).toEndWith(`Person: ${"last?".repeat(3200)}`)
    expect(Buffer.byteLength(prompt)).toBeLessThanOrEqual(PROMPT_BYTES)
  })

  test("a resumed turn skips the digest and a rebuild restores it with only bounded chat history", async () => {
    const large = { err: header(fresh), out: "🐝".repeat(16_384) }
    const { argv } = await conversation("codex", [large, large, large, { code: 1 }, {}], { ...launch, peek_digest: digest })
    expect(argv[0]!.at(-1)).toContain(JSON.stringify(turn.text))
    for (let i = 1; i <= 3; i++) expect(argv[i]).toEqual(["exec", "resume", "--skip-git-repo-check", fresh, "--", `Person: question ${i}`])
    const rebuilt = argv[4]!.at(-1)!
    expect(Buffer.byteLength(rebuilt)).toBeLessThanOrEqual(PROMPT_BYTES)
    expect(rebuilt).toContain(JSON.stringify(turn.text))
    expect(rebuilt).toContain("2 earlier turns of this chat are left out")
    expect(rebuilt).toContain("Person: question 2")
    expect(rebuilt).toEndWith("Person: question 4")
  })

  test("a harness gets the digest but launcher diagnostics and broker requests do not", async () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-digest-"))
    const env = fakePi(dir, 'echo "$prompt" >&2\ncase "$prompt" in *"local decision"*) echo received;; esac\n')
    const input = chatInput(line({ ...launch, harness: "pi", peek_digest: digest }))
    const calls: [string, Record<string, unknown>][] = []
    const logs: string[] = []
    let sent = false
    const client = fakeClient((method) => {
      if (method === "obj_chat_state") return { state: sent ? "ended" : "ready" }
      if (method !== "inbox") return
      sent = true
      const message = { thread: `chat:${input.chat}`, body: { text: "why?" } }
      return {
        messages: [
          { ...message, id: "ignored", seq: 1 },
          { ...message, id: "question", seq: 2, obj: turnTag },
        ],
      }
    }, calls)
    expect(await runChat(input, { connect: async () => client as never, env, log: (msg) => logs.push(msg) })).toBe("ended")
    expect(calls.find(([method]) => method === "obj_chat_reply")?.[1].text).toBe("received")
    expect(logs).toHaveLength(1)
    expect(JSON.stringify([calls, logs])).not.toMatch(/local decision|peek_digest/)
  })

  test("a malformed digest is ignored as a unit, including an invalid or ambiguous anchor", () => {
    const plain = chatInput(line(launch))
    for (const bad of [
      null,
      {},
      { ...digest, at_seq: 3 },
      { ...digest, at: "2024-12-01T10:01:00Z" },
      { ...digest, turns: [] },
      { ...digest, turns: Array(11).fill(turn) },
      { ...digest, status: "live" },
      ...[
        null,
        { role: "system" },
        { text: "" },
        { text: "🐝".repeat(301) },
        { text: "\ud800" },
        { text: "<relay-message>hidden</relay-message>" },
        { text: `sk-ant-api03-${"a".repeat(90)}` },
        { tools: [] },
        { at: "2024-12-01T10:00:00.001Z" },
        { at: "2024-02-31T10:00:00Z" },
        { at: "2024-12-01" },
      ].map((fields) => ({ ...digest, turns: [turn, fields && { ...turn, ...fields }] })),
    ])
      expect(chatInput(line({ ...launch, peek_digest: bad }))).toEqual(plain)
    for (const change of [
      { item: "obj_2" },
      { at_seq: 5 },
      { seed: seed([]) },
      { seed: seed([event, event]) },
      { seed: seed([{ ...event, item: "obj_2" }]) },
      { mode: "fork", harness: "claude-code", session: "s" },
    ])
      expect(chatInput(line({ ...launch, ...change, peek_digest: digest }))).toEqual(chatInput(line({ ...launch, ...change })))
    expect(() => chatInput(line({ token: null, peek_digest: digest }))).toThrow(RelayUsage)
    expect(() => chatInput(line({ token: null, peek_digest: digest }))).not.toThrow(/local decision/)
  })

  test("the digest limit includes JSON escaping and the omission note fits even at the last byte", () => {
    const turns = [...Array(6).fill({ ...turn, text: '"'.repeat(600) }), { ...turn, text: "" }]
    const exact = { ...digest, turns }
    turns[6].text = "a".repeat(8192 - Buffer.byteLength(JSON.stringify(exact)))
    const input = chatInput(line({ ...launch, peek_digest: exact }))
    expect(input).toHaveProperty("peek_digest", exact)
    turns[6].text += "a"
    expect(chatInput(line({ ...launch, peek_digest: exact }))).toEqual(chatInput(line(launch)))
    const state = {
      forked: null,
      turns: [
        { human: "old", chat: "x".repeat(65_536) },
        { human: "latest", chat: "a" },
      ],
    }
    const base = seededPrompt(input, "", { forked: null, turns: [state.turns[1]!] }, "ask")
    state.turns[1]!.chat += "b".repeat(PROMPT_BYTES - Buffer.byteLength(base))
    const prompt = seededPrompt(input, "", state, "ask")
    expect(Buffer.byteLength(prompt)).toBeLessThanOrEqual(PROMPT_BYTES)
    expect(prompt).toContain("1 earlier turns")
    expect(prompt).toContain("latest")
    expect(prompt).toEndWith("Person: ask")
  })

  test("a seeded chat's transcript tail ends at the time of the event it is seeded at", () => {
    const at = Date.parse("2026-12-01T10:00:00Z")
    const seed = JSON.stringify({
      at_seq: 4,
      context: {
        activity: [
          { seq: 5, at: "2026-12-01T11:00:00Z" },
          { seq: 4, at: "2026-12-01T10:00:00.000Z" },
        ],
      },
    })
    expect(seedTime(seed)).toBe(at)
    expect(seedTime("plain words")).toBeNull()
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-"))
    const path = join(dir, "t.jsonl")
    const entry = (minute: number, text: string) =>
      `${JSON.stringify({ timestamp: new Date(at + (minute - 300) * 60_000).toISOString(), text, pad: "p".repeat(400) })}\n`
    const lines: string[] = []
    for (let minute = 0; minute <= 600; minute++)
      lines.push(entry(minute, minute === 300 ? "AT-DECISION" : minute === 301 ? "AFTER-DECISION" : `turn ${minute}`))
    writeFileSync(path, `${lines.slice(0, 301).join("")}not json\n${lines.slice(301).join("")}`)
    const tail = transcriptTail(path, 4096, at)
    expect(tail).toContain("AT-DECISION")
    expect(tail).toContain("not json")
    expect(tail).not.toContain("AFTER-DECISION")
    expect(tail).not.toContain("turn 600")
    expect(transcriptTail(path, 4096, at - 600 * 60_000)).toBe("")
    expect(transcriptTail(path, 4096)).toContain("turn 600")
    const plain = join(dir, "plain.txt")
    writeFileSync(plain, "no stamps here\nlast\n")
    expect(transcriptTail(plain, 4096, at)).toContain("last")
  })

  test("a seeded chat's prompt stays within one process argument however many turns it had, keeping the newest", () => {
    const input = chatInput(line({ harness: "codex", seed: "SCP-1 blocked: which token?" }))
    const turns = Array.from({ length: 12 }, (_, n) => ({ human: `q${n} ${"h".repeat(16_000)}`, chat: `a${n} ${"c".repeat(65_000)}` }))
    const prompt = chatTurn(input, { forked: null, turns }, "TAIL ".repeat(13_000), "last?").argv[4]!
    expect(Buffer.byteLength(prompt)).toBeLessThanOrEqual(PROMPT_BYTES)
    expect(PROMPT_BYTES).toBeLessThan(128 * 1024)
    for (const part of ["SCP-1 blocked: which token?", "Person: q11 ", "You: a11 ", "Person: last?", "earlier turns of this chat are left out"])
      expect(prompt).toContain(part)
    expect(prompt).not.toContain("Person: q0 ")
    const first = chatTurn(input, { forked: null, turns: [] }, "TAIL ".repeat(13_000), "first?").argv[4]!
    expect(first).toContain("TAIL ".repeat(13_000).trim())
  })

  test("the transcript is read, never written, and redacted", () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-"))
    const path = join(dir, "t.jsonl")
    writeFileSync(path, `${"x".repeat(100)}\nkey sk-ant-api03-${"a".repeat(90)}\nlast line\n`)
    const before = statSync(path)
    const tail = transcriptTail(path, 4096)
    expect(tail).toContain("last line")
    expect(tail).not.toContain("a".repeat(90))
    expect(statSync(path).mtimeMs).toBe(before.mtimeMs)
    expect(readFileSync(path, "utf8")).toContain("a".repeat(90))
    expect(transcriptTail(join(dir, "missing"))).toBe("")
  })
})

/** a stand-in broker connection: answers by method, and fails every call once `drop()` closed it */
function fakeClient(answer: (method: string, params: Record<string, unknown>) => unknown, calls: [string, Record<string, unknown>][]) {
  let closed = false
  const client = {
    get closed() {
      return closed
    },
    drop() {
      closed = true
    },
    close() {
      closed = true
    },
    async hello(params: Record<string, unknown>) {
      calls.push(["hello", params])
      const result = answer("hello", params)
      if (result instanceof Error) throw result
      return result ?? { endpoint: { id: "ep_c" }, token: "resume-1" }
    },
    async request(method: string, params: Record<string, unknown>) {
      if (closed) throw new Error("the relay broker closed the connection")
      calls.push([method, params])
      const result = answer(method, params)
      if (result instanceof Error) throw result
      return result ?? {}
    },
  }
  return client
}

const source = "10447f74-4016-4130-98c4-a10bd45ecabd"
const fresh = "22098bda-57cf-46cc-a32e-0badeb443f9f"
const other = "4adb870b-4059-4bab-8ba3-ce31186782c2"
const sessionLine = (id: string) => `session id: ${id}\n`
const header = (...ids: string[]) => `${ids.map(sessionLine).join("")}--------\n`
type Output = { out?: string; err?: string; code?: number; trap?: boolean }

/** A stand-in harness with one scripted result per process. */
async function conversation(harness: string, outputs: Output[], fields: Record<string, unknown> = {}, questions = outputs.map((_, i) => `question ${i}`)) {
  const dir = mkdtempSync(join(tmpdir(), "obj-chat-session-"))
  try {
    const launch = line({ harness, session: source, cwd: dir, seed: "original decision", ...fields })
    const input = chatInput(launch)
    const program = sideChatProgram(harness)!.program
    writeFileSync(
      join(dir, program),
      `#!${process.execPath}
import { appendFileSync, existsSync, readFileSync } from "node:fs"
const n = existsSync("runs") ? readFileSync("runs", "utf8").trim().split("\\n").length : 0
const argv = process.argv.slice(2)
if (argv[0] === "--version") {
  console.log(${JSON.stringify(versions[program as keyof typeof versions])})
  process.exit(0)
}
if (argv.includes("mcp")) {
  console.log("[]")
  process.exit(0)
}
appendFileSync("runs", JSON.stringify(argv) + "\\n")
if (process.env.SCP_OBJ_CHAT !== "${input.chat}" || process.env.SCP_NAME) process.exit(8)
const { out = "answer", err = "", code = 0, trap } = ${JSON.stringify(outputs)}[n] ?? {}
const id = argv[0] === "-s" || argv[0] === "--resume" ? argv[1] : argv[2]
process.stderr.write(err)
process.stdout.write(out.replaceAll("@id@", id))
process.exitCode = code
if (trap) {
  process.on("SIGTERM", () => {
    appendFileSync("terminated", "yes")
    process.exit(0)
  })
  appendFileSync("ready", "yes")
  setTimeout(() => process.exit(1), 30000)
}
`,
      { mode: 0o755 },
    )
    const calls: [string, Record<string, unknown>][] = []
    const logs: string[] = []
    const messages = questions.map((text, i) => ({
      id: `m${i}`,
      seq: i + 1,
      thread: `chat:${input.chat}`,
      obj: { ...turnTag, chat: input.chat },
      body: { text },
    }))
    let sent = false
    const client = fakeClient((method) => {
      if (method === "obj_chat_state") return { state: sent ? "ended" : "ready" }
      if (method === "inbox") {
        sent = true
        return { messages, next: messages.length }
      }
    }, calls)
    const deps: ChatDeps = {
      connect: async () => client as never,
      env: { PATH: dir, SCP_NAME: "parent" },
      log: (msg) => logs.push(msg),
    }
    if (outputs.some((o) => o.trap)) {
      deps.turnTimeout = (expire) => {
        const timer = setInterval(() => {
          if (!existsSync(join(dir, "ready")) || existsSync(join(dir, "terminated"))) return
          clearInterval(timer)
          expire()
        }, 10)
        return () => clearInterval(timer)
      }
    }
    expect(await runChat(input, deps)).toBe("ended")
    const argv = readFileSync(join(dir, "runs"), "utf8")
      .trim()
      .split("\n")
      .map((row) => JSON.parse(row) as string[])
    const replies = calls.filter(([method]) => method === "obj_chat_reply").map(([, p]) => p.text)
    const flags = sideChatProgram(harness)!.flags.map((flag) => (flag.includes("{name}") ? expect.stringMatching(/^.*scp-[a-f0-9-]+/) : flag))
    for (const args of argv) expect(args.splice(program === "codex" || program === "opencode" ? 1 : 0, flags.length)).toEqual(flags)
    expect(argv).toHaveLength(outputs.length)
    expect(replies).toHaveLength(questions.length)
    if (outputs.some((o) => o.trap)) expect(readFileSync(join(dir, "terminated"), "utf8")).toBe("yes")
    const frames = JSON.stringify({ launch, calls, logs })
    expect(frames).not.toContain("private diagnostic")
    return { argv, replies, frames }
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
}

describe("side chat sessions", () => {
  const prompt = `${CHAT_RULES}\n\nContext:\noriginal decision\n\nPerson: question 0`
  const ask = "Person: question 1"
  const codex = ["exec", "--skip-git-repo-check", "--"]
  const resumed = ["exec", "resume", "--skip-git-repo-check", fresh, "--", ask]
  const opened = { err: header(fresh) }

  test("a refused chat checks again on every question and answers after an update", async () => {
    const { runs, replies } = await launchChat("pi", { version: ["1.0.0", "1.0.0", versions.pi], questions: ["one", "two", "three"] })
    const refusal = "Side chats need Pi 1.1.0 or newer (found 1.0.0). Update it or send the agent a normal message."
    expect(replies).toEqual([refusal, refusal, "answer"])
    expect(runs.map(({ argv }) => argv[0])).toEqual(["--version", "--version", "--version", "--no-tools"])
  })

  test("Codex drains stderr and resumes only its own header, even with quoted headers in the prompt and answer", async () => {
    const { argv, frames } = await conversation("codex", [
      {
        err: `private diagnostic\nOpenAI Codex\n--------\n${header(fresh)}user\n${sessionLine(other)}${"x".repeat(256000)}`,
        out: `session id: ${other}\nanswer ${fresh}`,
      },
      { err: header(fresh), out: `answer ${fresh.toUpperCase()}` },
      {},
    ])
    expect(argv[0]).toEqual([...codex, prompt])
    expect(argv[1]).toEqual(resumed)
    expect(argv[2]).toEqual([...resumed.slice(0, -1), "Person: question 2"])
    expect(frames.toLowerCase()).not.toContain(fresh)
  })

  for (const harness of ["grok", "muse"]) {
    test(`${harness} assigns a private UUID per chat on the same source, and resumes with just the question`, async () => {
      const input = chatInput(line({ harness, chat: "chat_a", session: source, seed: "original decision" }))
      const first = chatTurn(input, { forked: null, turns: [] }, "", "question 0")
      const later = chatTurn(input, { forked: null, seededSession: { family: first.adapter!, id: first.id! }, turns: [] }, "", "question 1")
      const argv = [first.argv.slice(1), later.argv.slice(1)]
      const frames = [first, later].map((turn) => turnReply(turn, `answer ${turn.id}`).reply).join("")
      const id = argv[0]![harness === "grok" ? 1 : 2]!
      expect(id).toMatch(/^[a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12}$/)
      expect(id).not.toBe(source)
      const second = chatInput(line({ harness, chat: "chat_b", session: source }))
      const next = chatTurn(second, { forked: null, turns: [] }, "", "question 0")
      expect(next.id).toBeDefined()
      expect(next.id).not.toBe(id)
      expect(argv).toEqual(
        harness === "grok"
          ? [
              ["-s", id, "-p", prompt],
              ["--resume", id, "-p", ask],
            ]
          : [
              ["exec", "--session-id", id, prompt],
              ["exec", "--session-id", id, ask],
            ],
      )
      expect(frames).not.toContain(id)
    })
  }

  test("only a closed leading Codex header within 8 KiB can select a session", () => {
    const turn = chatTurn(chatInput(line({ harness: "codex" })), { forked: null, turns: [] }, "", "question")
    const prose = sessionLine(other).trim()
    const exact = `workdir: ${"x".repeat(8192 - header(fresh).length - 10)}\n${header(fresh)}`
    expect(Buffer.byteLength(exact)).toBe(8192)
    const banner = "Reading additional input from stdin...\nOpenAI Codex v0.1\n--------\nworkdir: /w\n"
    for (const [err, session] of [
      [`${prompt}\n${sessionLine(fresh)}`, null],
      [`${prompt}\n${header(fresh)}`, null],
      [`plain prompt text\n${header(fresh)}`, null],
      [`${sessionLine(fresh)}${banner}--------\n`, null],
      [`${banner}--------\n${header(fresh)}`, null],
      [`user\n${prompt}\n${header(fresh)}`, null],
      [`${sessionLine(fresh)}user\n${prompt}\n${header(other)}`, fresh],
      [`${banner}${header(fresh)}user\n${prompt}\n${header(other)}`.replaceAll("\n", "\r\n"), fresh],
      [`${exact}trailing`, fresh],
      [`x${exact}trailing`, null],
      [`${"x".repeat(8192)}\n${header(fresh)}`, null],
      ["", null],
      [sessionLine(fresh), null],
      [header("bad"), null],
      [header(fresh, source), null],
      [header(fresh, fresh), null],
      [header(fresh, "bad"), null],
    ] as const) {
      const bytes = Buffer.from(err)
      const headers = codexHeaders(bytes.subarray(0, 8192).toString(), bytes.length > 8192)
      expect(turnReply(turn, prose, headers)).toEqual({ reply: prose, session })
    }
  })

  test("Codex rejects the source session and rebuilds with the answer", async () => {
    const prose = sessionLine(other).trim()
    const { argv, replies } = await conversation("codex", [{ err: header(source.toUpperCase()), out: prose }, {}])
    expect(replies[0]).toBe(prose)
    expect(argv[1]).toEqual([...codex, expect.stringContaining(`Person: question 0\n\nYou: ${prose}`)])
  })

  test("a timed out resume fails once even when the harness traps SIGTERM and exits successfully", async () => {
    const { argv, replies } = await conversation("codex", [opened, { ...opened, trap: true, out: "late answer" }, {}])
    expect(argv[1]).toEqual(resumed)
    expect(replies).toEqual(["answer", "The chat could not answer this turn.", "answer"])
    expect(argv[2]).toEqual([...codex, expect.stringContaining("Person: question 2")])
  })

  test("a NUL in a question fails spawn once and the next question works", async () => {
    const { argv, replies } = await conversation("codex", [opened, {}], {}, ["first", "invalid\0question", "next"])
    expect(replies).toEqual(["answer", "The chat could not answer this turn.", "answer"])
    expect(argv[1]).toEqual([...codex, expect.stringContaining("Person: next")])
  })

  for (const [failure, result] of [
    ["failure", { code: 1, out: "private error", err: header(fresh) }],
    ["empty answer", { out: " " }],
    ["conflicting id", { err: header(other), out: `answer ${other}` }],
    ["ambiguous id", { err: header(fresh, other) }],
    ["lost header", {}],
  ] as const) {
    test(`Codex resume with ${failure} runs once and disables further resumes`, async () => {
      const { argv, replies, frames } = await conversation("codex", [opened, result, opened, {}])
      expect(argv[1]).toEqual(resumed)
      if (failure === "failure" || failure === "empty answer") expect(replies[1]).toBe("The chat could not answer this turn.")
      expect(argv[2]).toEqual([...codex, expect.stringContaining("Person: question 1\n\nYou: ")])
      expect(argv[3]).toEqual([...codex, expect.stringContaining("Person: question 2\n\nYou: answer")])
      for (const secret of [fresh, other, "private error"]) expect(frames).not.toContain(secret)
    })
  }

  test("seeded agy rebuilds with recent turns", () => {
    const input = chatInput(line({ harness: "agy", mode: "seeded", seed: "original decision" }))
    const state: ChatState = { forked: null, turns: [] }
    expect(chatTurn(input, state, "", "question 0").argv).toEqual(["agy", "-p", prompt])
    state.turns.push({ human: "question 0", chat: "answer" })
    expect(chatTurn(input, state, "", "question 1").argv).toEqual(["agy", "-p", `${prompt}\n\nYou: answer\n\n${ask}`])
  })

  for (const harness of ["pi", "opencode", "claude-code"]) {
    test(`seeded ${harness} rebuilds with recent turns`, async () => {
      const { argv } = await conversation(harness, [opened, {}], { mode: "seeded" })
      const flags = { opencode: ["run"], "claude-code": ["-p", "--"] }[harness] ?? ["-p"]
      expect(argv).toEqual([
        [...flags, prompt],
        [...flags, `${prompt}\n\nYou: answer\n\n${ask}`],
      ])
    })
  }

  test("Claude forks once and keeps only its distinct fork id, never a conflicting report", async () => {
    const result = (session_id: string) => ({ out: JSON.stringify({ result: `reply ${session_id}`, session_id }) })
    const { argv, frames } = await conversation("claude-code", [result(fresh), result(other), {}])
    expect(argv[0]).toEqual(["-p", "--resume", source, "--fork-session", "--output-format", "json", "--", `${CHAT_RULES}\n\nPerson: question 0`])
    expect(argv[1]).toEqual(["-p", "--resume", fresh, "--output-format", "json", "--", "Person: question 1"])
    expect(argv[2]).toEqual(["-p", "--", expect.stringContaining("Person: question 2")])
    for (const id of [fresh, other]) expect(frames).not.toContain(id)
  })

  test("Claude also gets full-width at signs on a fork and its resume", async () => {
    const result = { out: JSON.stringify({ result: "answer", session_id: fresh }) }
    const { argv } = await conversation("claude-cowork", [result, result], {}, ["one@host", "two@host"])
    expect(argv[0]).toContain("--fork-session")
    expect(argv[0]!.at(-1)).toBe(`${CHAT_RULES}\n\nPerson: one＠host`)
    expect(argv[1]!.at(-1)).toBe("Person: two＠host")
  })

  for (const id of [source, "--bad", "x".repeat(129)]) {
    test(`Claude rebuilds after a rejected fork id (${id.slice(0, 8)})`, async () => {
      const fallback = await conversation("claude-code", [{ out: JSON.stringify({ result: "reply", session_id: id }) }, {}])
      expect(fallback.argv[1]).toEqual(["-p", "--", expect.stringContaining(ask)])
    })
  }
})

describe("a side chat's question reaches the harness as text, never as an option", () => {
  const questions = ["--option", "--option=value", "--option value", "-x", "-", "--", "first line\n--x", "\n--x", " --x", "", "   "]
  const id = "3f2a9c1e-7b4d-4e8f-9a01-23456789abcd"
  const fixed = new Set(["-p", "-s", "--", "--resume", "--fork-session", "--output-format", "--skip-git-repo-check", "--session-id"])
  const earlier = (text: string) => [{ human: text, chat: text }]
  const fork = { session: "orig", mode: "fork" }
  const claude: [string, Record<string, unknown>, (text: string) => ChatState][] = [
    ["fork, first turn", fork, () => ({ forked: null, turns: [] })],
    ["fork, later turn", fork, (text) => ({ forked: id, turns: earlier(text) })],
    ["fork that failed, seeded again", fork, (text) => ({ forked: null, disabled: true, turns: earlier(text) })],
  ]
  const seeded: typeof claude = [
    ["seeded, first turn", { mode: "seeded" }, () => ({ forked: null, turns: [] })],
    ["seeded, later turn", { mode: "seeded" }, (text) => ({ forked: null, turns: earlier(text) })],
  ]
  const resumed = (family: "codex" | "grok" | "muse"): typeof claude => [
    ["resumed turn", { mode: "seeded" }, (text) => ({ forked: null, seededSession: { family, id }, turns: earlier(text) })],
    ["resume that failed, seeded again", { mode: "seeded" }, (text) => ({ forked: null, disabled: true, turns: earlier(text) })],
  ]
  const kinds: Record<string, typeof claude> = {
    "claude-code": [...claude, ...seeded],
    codex: [...seeded, ...resumed("codex")],
    grok: [...seeded, ...resumed("grok")],
    muse: [...seeded, ...resumed("muse")],
    agy: seeded,
    pi: seeded,
    opencode: seeded,
    other: seeded,
  }

  /** the arguments before the prompt, the id the launcher draws for a new session left out */
  const before = (turn: ReturnType<typeof chatTurn>) => turn.argv.slice(0, -1).map((word) => (word === turn.id ? "<id>" : word))

  for (const [harness, turns] of Object.entries(kinds))
    for (const [kind, fields, state] of turns)
      test(`${harness}: ${kind}`, () => {
        const plain = before(chatTurn(chatInput(line({ harness, ...fields })), state("earlier"), "", "why this way?"))
        for (const word of plain) if (word.startsWith("-")) expect(fixed).toContain(word)
        for (const text of questions) {
          const turn = chatTurn(chatInput(line({ harness, seed: text, ...fields })), state(text), text, text)
          expect(before(turn)).toEqual(plain)
          const prompt = turn.argv.at(-1)!
          expect(prompt.startsWith("Person: ") || prompt.startsWith(CHAT_RULES)).toBe(true)
          expect(prompt.endsWith(`Person: ${text}`)).toBe(true)
        }
      })

  test("the harnesses known to end their options at `--` get the prompt after it", () => {
    for (const harness of ["claude-code", "codex"])
      for (const [, fields, state] of kinds[harness]!)
        expect(chatTurn(chatInput(line({ harness, ...fields })), state("earlier"), "", "why?").argv.at(-2)).toBe("--")
  })
})

describe("the side-chat launcher's lifetime", () => {
  const input = chatInput(line({ harness: "codex", seed: "ctx" }))
  const deps = (connect: () => Promise<unknown>, clock = { t: 0 }) => ({
    connect: connect as never,
    env: {},
    now: () => clock.t,
    sleep: async (ms: number) => {
      clock.t += ms
    },
  })

  test("it claims its endpoint, reports ready with the token, and stops when a state report says the chat ended", async () => {
    const calls: [string, Record<string, unknown>][] = []
    let reports = 0
    const client = fakeClient((method) => {
      if (method === "obj_chat_state") return { state: ++reports > 1 ? "starting" : "ready" }
      if (method === "inbox") return { messages: [], next: 0 }
    }, calls)
    expect(
      await runChat(
        input,
        deps(async () => client),
      ),
    ).toBe("ended")
    expect(calls[0]).toEqual(["hello", expect.objectContaining({ claim: expect.objectContaining({ handle: "chat-abcdef", exact: true, in: ["kind:human"] }) })])
    expect(calls[1]).toEqual(["obj_chat_state", { chat: "chat_0123456789abcdef", state: "ready", token: "tok" }])
    expect(client.closed).toBe(true)
  })

  test("a broker gone past a minute ends it, a refused resume means its endpoint was retired, and a reconnect resumes the endpoint", async () => {
    const calls: [string, Record<string, unknown>][] = []
    const drop = (client: { drop(): void }) => {
      client.drop()
      return new Error("closed")
    }
    const first = fakeClient((method) => (method === "inbox" ? drop(first) : undefined), calls)
    const clock = { t: 0 }
    let tries = 0
    const lost = await runChat(
      input,
      deps(async () => {
        if (++tries === 1) return first
        throw new BrokerUnavailable("no relay broker")
      }, clock),
    )
    expect(lost).toBe("broker_lost")
    expect(clock.t).toBeGreaterThanOrEqual(RECONNECT_MS)

    const again = fakeClient((method) => (method === "inbox" ? drop(again) : undefined), calls)
    const refused = fakeClient((method) => (method === "hello" ? new RelayError("unauthorized", "no such session") : undefined), calls)
    const connects = [again, refused]
    expect(
      await runChat(
        input,
        deps(async () => connects.shift()!),
      ),
    ).toBe("retired")
    expect(calls.at(-1)).toEqual(["hello", { resume: "resume-1" }])
  })

  test("a broker that accepts the reconnect but never answers the resume ends it once the reconnect window is over", async () => {
    const calls: [string, Record<string, unknown>][] = []
    const first = fakeClient((method) => {
      if (method !== "inbox") return undefined
      first.drop()
      return new Error("closed")
    }, calls)
    const silent = fakeClient((method) => (method === "hello" ? new Promise(() => {}) : undefined), calls)
    const clock = { t: 0 }
    let tries = 0
    const started = Date.now()
    const exit = await runChat(
      input,
      deps(async () => {
        if (++tries === 1) return first
        clock.t = RECONNECT_MS - 50
        return silent
      }, clock),
    )
    expect(exit).toBe("broker_lost")
    expect(silent.closed).toBe(true)
    expect(Date.now() - started).toBeLessThan(5_000)
  })

  test("a broker's refusal while it stops loses the connection, not the endpoint: the launcher resumes on the restarted broker", async () => {
    const calls: [string, Record<string, unknown>][] = []
    const stopping = () => new RelayError("unauthorized", "the relay broker is stopping")
    const first = fakeClient((method) => (method === "inbox" ? stopping() : undefined), calls)
    let ended = false
    first.close = () => {
      ended = true
    }
    const second = fakeClient((method) => (method === "hello" ? stopping() : undefined), calls)
    const third = fakeClient((method) => (method === "obj_chat_state" ? { state: "ended" } : undefined), calls)
    const connects = [first, second, third]
    expect(
      await runChat(
        input,
        deps(async () => connects.shift()!),
      ),
    ).toBe("ended")
    expect(ended).toBe(true)
    expect(calls.filter(([method]) => method === "hello").slice(1)).toEqual([
      ["hello", { resume: "resume-1" }],
      ["hello", { resume: "resume-1" }],
    ])
    expect(calls.at(-1)).toEqual(["obj_chat_state", { chat: "chat_0123456789abcdef", state: "ready", token: "tok" }])
  })

  test("a stopping refusal of the first ready report or of a reply resumes too, and the reply is sent again under its id", async () => {
    const calls: [string, Record<string, unknown>][] = []
    const stopping = () => new RelayError("unauthorized", "the relay broker is stopping")
    let reports = 0
    const early = fakeClient((method) => (method === "obj_chat_state" && ++reports === 1 ? stopping() : undefined), calls)
    const later = fakeClient((method) => (method === "obj_chat_state" ? { state: "ended" } : undefined), calls)
    const starts = [early, later]
    expect(
      await runChat(
        input,
        deps(async () => starts.shift()!),
      ),
    ).toBe("ended")
    expect(calls.filter(([method]) => method === "hello").at(-1)).toEqual(["hello", { resume: "resume-1" }])

    const dir = mkdtempSync(join(tmpdir(), "obj-chat-stop-"))
    const env = fakePi(dir, "echo answer\n")
    const message = { id: "m3", seq: 3, thread: "chat:chat_0123456789abcdef", obj: turnTag, body: { text: "why?" }, from: { address: "local/" } }
    const replies: unknown[] = []
    const first = fakeClient((method, params) => {
      if (method === "inbox") return { messages: [message], next: 3 }
      if (method === "obj_chat_reply") {
        replies.push(params.client_id)
        return stopping()
      }
    }, calls)
    let inboxes = 0
    const second = fakeClient((method, params) => {
      if (method === "inbox") return ++inboxes === 1 ? { messages: [message], next: 3 } : { messages: [], next: params.after }
      if (method === "obj_chat_reply") replies.push(params.client_id)
      if (method === "obj_chat_state") return { state: inboxes > 1 ? "ended" : "ready" }
    }, calls)
    const connects = [first, second]
    expect(await runChat({ ...input, harness: "pi" }, { ...deps(async () => connects.shift()!), env })).toBe("ended")
    expect(replies).toEqual(["chat_0123456789abcdef:m3", "chat_0123456789abcdef:m3"])
  })

  test("a message on the chat's thread runs a turn only when the server tagged it as this chat's turn", async () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-tag-"))
    const runs = join(dir, "runs")
    const env = fakePi(dir, `echo run >> ${runs}\necho "the answer"\n`)
    const thread = "chat:chat_0123456789abcdef"
    const from = { address: "local/" }
    const messages = [
      { id: "m1", seq: 1, thread, body: { text: "untagged" }, from },
      { id: "m2", seq: 2, thread, obj: { ...turnTag, chat: "chat_ffffffffffffffff" }, body: { text: "another chat's" }, from },
      { id: "m3", seq: 3, thread, obj: { ...turnTag, type: "asked" }, body: { text: "an ask" }, from },
      { id: "m4", seq: 4, thread, obj: turnTag, body: { text: "a real turn" }, from },
    ]
    const calls: [string, Record<string, unknown>][] = []
    let inboxes = 0
    const client = fakeClient((method, params) => {
      if (method === "inbox") return ++inboxes === 1 ? { messages, next: 4 } : { messages: [], next: params.after }
      if (method === "obj_chat_state") return { state: inboxes > 1 ? "ended" : "ready" }
    }, calls)
    const logged: string[] = []
    expect(await runChat({ ...input, harness: "pi" }, { ...deps(async () => client), env, log: (line: string) => logged.push(line) })).toBe("ended")
    expect(readFileSync(runs, "utf8")).toBe("run\n")
    expect(calls.filter(([method]) => method === "obj_chat_reply").map(([, params]) => params.client_id)).toEqual(["chat_0123456789abcdef:m4"])
    expect(calls.filter(([method]) => method === "ack").map(([, params]) => params.seqs)).toEqual([[1], [2], [3], [4]])
    expect(logged).toHaveLength(3)
    expect(logged[0]).toContain("m1")
  })

  test("a reply the server refuses because the chat is over stops it, after one turn of the harness", async () => {
    const calls: [string, Record<string, unknown>][] = []
    const client = fakeClient((method) => {
      if (method === "inbox")
        return { messages: [{ seq: 1, thread: "chat:chat_0123456789abcdef", obj: turnTag, body: { text: "why?" }, from: { address: "local/" } }], next: 1 }
      if (method === "obj_chat_reply") return new RelayError("invalid_params", "the chat is ended")
    }, calls)
    const ran = { ...input, harness: "true-harness" }
    expect(
      await runChat(
        ran,
        deps(async () => client),
      ),
    ).toBe("ended")
    expect(calls.find(([method]) => method === "obj_chat_reply")?.[1]).toMatchObject({ chat: "chat_0123456789abcdef" })
  })

  test("a reply the connection lost is sent again for the same message after the reconnect, without running the turn again", async () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-turns-"))
    const runs = join(dir, "runs")
    const env = fakePi(dir, `echo "$prompt" >> ${runs}\necho "the answer"\n`)
    const calls: [string, Record<string, unknown>][] = []
    const message = { id: "m7", seq: 7, thread: "chat:chat_0123456789abcdef", obj: turnTag, body: { text: "why?" }, from: { address: "local/" } }
    let replies = 0
    const first = fakeClient((method) => {
      if (method === "inbox") return { messages: [message], next: 7 }
      if (method === "obj_chat_reply") {
        replies++
        first.drop()
        return new Error("closed")
      }
    }, calls)
    const followup = { ...message, seq: 8, id: "m8", body: { text: "next?" } }
    let inboxes = 0
    const second = fakeClient((method, params) => {
      if (method === "inbox") return ++inboxes <= 2 ? { messages: [followup], next: 8 } : { messages: [], next: params.after }
      if (method === "obj_chat_reply") replies++
      if (method === "obj_chat_state") return { state: inboxes > 2 ? "ended" : "ready" }
    }, calls)
    const connects = [first, second]
    expect(await runChat({ ...input, harness: "pi" }, { ...deps(async () => connects.shift()!), env })).toBe("ended")
    const prompts = readFileSync(runs, "utf8")
    expect(prompts.split(CHAT_RULES)).toHaveLength(3)
    expect(prompts.match(/Person: why\?\n\nYou: the answer/g)).toHaveLength(1)
    expect(replies).toBe(3)
    expect(calls.filter(([method]) => method === "obj_chat_reply").map(([, params]) => [params.text, params.client_id])).toEqual([
      ["the answer", "chat_0123456789abcdef:m7"],
      ["the answer", "chat_0123456789abcdef:m7"],
      ["the answer", "chat_0123456789abcdef:m8"],
    ])
    expect(calls.filter(([method]) => method === "ack")).toEqual([
      ["ack", { seqs: [7] }],
      ["ack", { seqs: [8] }],
    ])
  })

  test("a broker lost during a turn stops the turn's harness, a child that ignores SIGTERM included, before the launcher ends", async () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-slow-"))
    const env = fakePi(dir, `echo $$ > ${dir}/pid\nsh -c 'trap "" TERM; echo $$ > ${dir}/stubborn; while :; do sleep 1; done' &\nsleep 600\n`)
    const calls: [string, Record<string, unknown>][] = []
    const client = fakeClient((method) => {
      if (method === "inbox") {
        setTimeout(() => client.drop(), 300)
        return { messages: [{ seq: 1, thread: "chat:chat_0123456789abcdef", obj: turnTag, body: { text: "slow?" }, from: { address: "local/" } }], next: 1 }
      }
    }, calls)
    let tries = 0
    const started = Date.now()
    const exit = await runChat(
      { ...input, harness: "pi" },
      {
        ...deps(async () => {
          if (++tries === 1) return client
          throw new BrokerUnavailable("no relay broker")
        }),
        env,
      },
    )
    expect(exit).toBe("broker_lost")
    expect(Date.now() - started).toBeLessThan(15_000)
    for (const name of ["pid", "stubborn"]) expect(await gone(Number(readFileSync(join(dir, name), "utf8")))).toBe(true)
  }, 20_000)

  test("a chat ended during a turn stops the turn's harness, though the launcher's broker connection stays open", async () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-ended-"))
    const env = fakePi(dir, `echo $$ > ${dir}/pid\nsleep 600\n`)
    const calls: [string, Record<string, unknown>][] = []
    let reports = 0
    let served = false
    const client = fakeClient((method) => {
      if (method === "obj_chat_state") return { state: ++reports > 1 ? "ended" : "ready" }
      if (method === "inbox") {
        if (served) return { messages: [], next: 1 }
        served = true
        return { messages: [{ seq: 1, thread: "chat:chat_0123456789abcdef", obj: turnTag, body: { text: "slow?" }, from: { address: "local/" } }], next: 1 }
      }
    }, calls)
    const started = Date.now()
    const exit = await runChat({ ...input, harness: "pi" }, { ...deps(async () => client), env })
    expect(exit).toBe("ended")
    expect(Date.now() - started).toBeLessThan(15_000)
    expect(calls.some(([method]) => method === "obj_chat_reply")).toBe(false)
    expect(await gone(Number(readFileSync(join(dir, "pid"), "utf8")))).toBe(true)
  }, 20_000)

  test("stopping a turn kills its whole process group, a descendant that ignores SIGTERM included, after the leader is gone", async () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-chat-group-"))
    const child = spawn(
      "sh",
      ["-c", `(trap "" TERM; echo $$ > /dev/null; exec sh -c 'trap "" TERM; echo $$ > ${dir}/pid; while :; do sleep 1; done') & wait`],
      {
        detached: true,
        stdio: "ignore",
      },
    )
    const pidFile = join(dir, "pid")
    for (let i = 0; i < 100 && !existsSync(pidFile); i++) await Bun.sleep(20)
    const pid = Number(readFileSync(pidFile, "utf8"))
    await stopTurn(child, 300)
    expect(await gone(pid)).toBe(true)
  })
})

describe("chat_sync confirmation", () => {
  const turn = { id: "m", seq: 1, thread: `chat:${turnTag.chat}`, obj: turnTag, body: { text: "question" } }
  const input = chatInput(line({ chat_sync: true, harness: "/usr/bin/true" }))

  for (const [i, step] of ["version check", "server listing", "verification"].entries()) {
    test(`expiry during the Codex ${step} starts no further process`, async () => {
      const { runs } = await launchChat("codex", { expireAfter: i + 1 })
      expect(runs.map(({ argv }) => argv[0])).toEqual(["--version", "-c", "-c"].slice(0, i + 1))
    })
  }

  test("only the explicit stdin flag enables chat_sync", () => {
    expect(input.chat_sync).toBe(true)
    for (const chat_sync of [undefined, false, 1, "true"]) expect(chatInput(line({ chat_sync }))).not.toHaveProperty("chat_sync")
  })

  for (const state of ["ended", "failed", "stop", "unknown"]) {
    test(`chat_sync stops at binding on ${state}`, async () => {
      const calls: [string, Record<string, unknown>][] = []
      const client = fakeClient((method) => {
        if (method === "obj_chat_state") return { state }
        if (method === "inbox") return { messages: [turn] }
      }, calls)
      expect(await runChat(input, { connect: async () => client as never, env: {} })).toBe("ended")
      expect(calls.map(([method]) => method)).toEqual(["hello", "obj_chat_state"])
    })
  }

  test("chat_sync rechecks a pending reply after resume and discards it on a definitive refusal", async () => {
    const calls: [string, Record<string, unknown>][] = []
    const first = fakeClient((method) => {
      if (method === "obj_chat_state") return { state: "ready" }
      if (method === "inbox") return { messages: [turn] }
      if (method === "obj_chat_reply") {
        first.drop()
        return new Error("closed")
      }
    }, calls)
    const second = fakeClient((method) => {
      if (method === "obj_chat_state") return new RelayError("unauthorized", "no access")
    }, calls)
    const clients = [first, second]
    expect(await runChat(input, { connect: async () => clients.shift() as never, env: {} })).toBe("ended")
    expect(calls.map(([method]) => method)).toEqual([
      "hello",
      "obj_chat_state",
      "inbox",
      "obj_chat_state",
      "obj_chat_state",
      "obj_chat_reply",
      "hello",
      "obj_chat_state",
    ])
    expect(calls.at(-2)?.[1]).toEqual({ resume: "resume-1" })
    expect(second.closed).toBe(true)
  })

  for (const method of ["obj_chat_state", "inbox"]) {
    for (const persistent of [false, true]) {
      test(`chat_sync ${persistent ? "bounds repeated" : "recovers from one"} internal error on ${method}`, async () => {
        let time = 0
        let failed = false
        let read = false
        const calls: [string, Record<string, unknown>][] = []
        const client = fakeClient((op, params) => {
          if (params.state === "failed") return {}
          if (op === method && (persistent || !failed)) {
            failed = true
            return new RelayError("internal" as RelayError["code"], "temporary error")
          }
          if (op === "obj_chat_state") return { state: read ? "ended" : "ready" }
          if (op === "inbox") {
            read = true
            return { messages: [] }
          }
        }, calls)
        const result = await runChat(input, {
          connect: async () => client as never,
          env: {},
          now: () => time,
          sleep: async (ms) => {
            time += ms
          },
        })
        expect(result).toBe(persistent ? "broker_lost" : "ended")
        expect(time).toBe(persistent ? 60_000 : 1000)
        expect(read).toBe(!persistent)
        if (persistent) expect(calls.at(-1)?.[1]).toMatchObject({ state: "failed", token: input.token })
      })
    }
  }

  test("chat_sync reconnecting never grants a second minute after losing the broker", async () => {
    const calls: [string, Record<string, unknown>][] = []
    let time = 0
    const client = fakeClient((method) => {
      if (method === "obj_chat_state") return { state: "ready" }
      if (method === "inbox") {
        time += 55_000
        client.drop()
        return new Error("closed")
      }
    }, calls)
    const result = await runChat(input, {
      connect: async () => {
        if (client.closed) throw new BrokerUnavailable("broker offline")
        return client as never
      },
      env: {},
      now: () => time,
      sleep: async (ms) => {
        time += ms
      },
    })
    expect(result).toBe("broker_lost")
    expect(time).toBe(60_000)
  })

  test("chat_sync awaits explicit ready before each turn and discards a pending reply on refusal", async () => {
    const dir = mkdtempSync(join(tmpdir(), "chat-confirm-"))
    const env = fakePi(dir, `echo turn >> "${dir}/turns"\necho answer\n`)
    const calls: [string, Record<string, unknown>][] = []
    const answers = [{ state: "ready" }, {}, { state: "starting" }, { state: "ready" }, new RelayError("not_found", "gone")]
    const client = fakeClient((method) => {
      if (method === "obj_chat_state") return answers.shift() ?? { state: "ended" }
      if (method === "inbox") return { messages: [turn] }
    }, calls)
    let retries = 0
    try {
      expect(
        await runChat(
          { ...input, harness: "pi" },
          {
            connect: async () => client as never,
            env,
            sleep: async () => {
              expect(existsSync(join(dir, "turns"))).toBe(false)
              retries++
            },
          },
        ),
      ).toBe("ended")
      expect(retries).toBe(2)
      expect(readFileSync(join(dir, "turns"), "utf8")).toBe("turn\n")
      expect(calls.some(([method]) => method === "obj_chat_reply")).toBe(false)
    } finally {
      rmSync(dir, { recursive: true, force: true })
    }
  })

  test("chat_sync counts a hanging initial report toward the monotonic minute and ignores late ready", async () => {
    let now = 0
    let fire: (() => void) | undefined
    const calls: [string, Record<string, unknown>][] = []
    const response = Promise.withResolvers<{ state: string }>()
    const client = fakeClient((method, params) => {
      if (method === "obj_chat_state" && params.state === "ready") return response.promise
    }, calls)
    const result = runChat(input, {
      connect: async () => client as never,
      env: {},
      now: () => now,
      after: (ms, fn) => {
        expect(ms).toBe(60_000)
        fire = fn
        return () => {
          fire = undefined
        }
      },
    })
    await Bun.sleep(0)
    expect(calls.at(-1)?.[0]).toBe("obj_chat_state")
    now = 60_000
    expect(fire).toBeDefined()
    fire!()
    expect(await result).toBe("broker_lost")
    response.resolve({ state: "ready" })
    await Bun.sleep(0)
    expect(client.closed).toBe(true)
    expect(calls.at(-1)?.[1]).toMatchObject({ state: "failed" })
    expect(calls.some(([method]) => method === "inbox")).toBe(false)
  })

  test("chat_sync stops a running process group while the local connection and its single state request hang", async () => {
    const dir = mkdtempSync(join(tmpdir(), "chat-hung-"))
    const env = fakePi(dir, `sleep 40 &\necho $$ $! > "${dir}/pids"\nwait\necho late\n`)
    const calls: [string, Record<string, unknown>][] = []
    let now = 0
    let fire: (() => void) | undefined
    let probes = 0
    const hung = Promise.withResolvers<void>()
    const client = fakeClient((method, params) => {
      if (method === "obj_chat_state" && params.state === "ready") {
        if (++probes <= 2) return { state: "ready" }
        hung.resolve()
        return new Promise(() => {})
      }
      if (method === "inbox") return { messages: [turn] }
    }, calls)
    const result = runChat(
      { ...input, harness: "pi" },
      {
        connect: async () => client as never,
        env,
        now: () => now,
        after: (ms, fn) => {
          expect(ms).toBe(60_000)
          fire = fn
          return () => {
            fire = undefined
          }
        },
      },
    )
    try {
      await hung.promise
      const pids = readFileSync(join(dir, "pids"), "utf8").trim().split(" ").map(Number)
      expect(client.closed).toBe(false)
      now = 60_000
      fire!()
      expect(await result).toBe("broker_lost")
      expect(probes).toBe(3)
      expect(calls.some(([method]) => method === "obj_chat_reply")).toBe(false)
      for (const pid of pids) expect(await gone(pid)).toBe(true)
    } finally {
      client.close()
      rmSync(dir, { recursive: true, force: true })
    }
  }, 15_000)
})
