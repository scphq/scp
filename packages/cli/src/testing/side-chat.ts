import { expect } from "bun:test"
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { chatInput, runChat } from "../obj-chat"

export const source = "10447f74-4016-4130-98c4-a10bd45ecabd"
export const session = "22098bda-57cf-46cc-a32e-0badeb443f9f"
export const versions = { claude: "2.1.337 (Claude Code)", codex: "codex-cli 0.177.1", opencode: "1.18.34", pi: "1.1.0" }

type Run = { argv: string[]; names: string[]; config?: string; pid: number }
type Options = {
  version?: string | string[]
  failure?: "slow" | "error"
  mode?: "fork" | "seeded"
  failFork?: boolean
  questions?: string[]
  env?: Record<string, string>
  expireAfter?: number
}

/** Only the broker is in memory. All program invocations go through PATH and leave a record. */
export async function launch(harness: string, options: Options = {}) {
  const cwd = mkdtempSync(join(tmpdir(), "scp-turn-"))
  const log = join(cwd, "runs")
  const runs = (): Run[] =>
    existsSync(log)
      ? readFileSync(log, "utf8")
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line))
      : []
  function stopSlowCheck() {
    for (const { pid, argv } of runs()) {
      if (argv[0] !== "--version") continue
      try {
        process.kill(pid, "SIGKILL")
      } catch {}
    }
  }
  const program = harness === "claude-code" ? "claude" : harness
  const version = options.version ?? versions[program as keyof typeof versions]
  const script = `#!${process.execPath}
import { appendFileSync } from "node:fs"
const argv = process.argv.slice(2)
appendFileSync(${JSON.stringify(log)}, JSON.stringify({ argv, names: Object.keys(process.env), config: process.env.OPENCODE_CONFIG_CONTENT, pid: process.pid }) + "\\n")
if (argv[0] === "--version") {
  if (${options.failure === "slow"}) setInterval(() => {}, 1000)
  else {
    console.log(process.env.FIXTURE_VERSION)
    if (${options.failure === "error"}) process.exitCode = 1
  }
} else if (argv.includes("mcp") && argv.includes("list")) {
  console.log(JSON.stringify([{ name: "fixture", enabled: !argv.includes("mcp_servers.fixture.enabled=false") }]))
} else if (argv.includes("--resume")) {
  if (${!!options.failFork}) process.exit(1)
  console.log(JSON.stringify({ result: "answer", session_id: "${session}" }))
} else {
  if (argv.includes("exec")) console.error("session id: ${session}\\n--------")
  console.log("answer")
}
`
  let overdue = false
  const deadline =
    options.failure === "slow"
      ? setTimeout(() => {
          overdue = true
          stopSlowCheck()
        }, 20_000)
      : undefined
  try {
    for (const name of new Set([program, ...(harness.toLowerCase().startsWith("claude") ? ["claude"] : [])]))
      writeFileSync(join(cwd, name), script, { mode: 0o755 })
    const chat = "chat_0123456789abcdef"
    const input = chatInput(
      JSON.stringify({
        scp: 1,
        event: "chat",
        chat,
        endpoint: "chat-abcdef",
        token: "tok",
        cwd,
        harness,
        session: source,
        mode: options.mode,
        chat_sync: !!options.expireAfter,
        seed: "original decision",
      }),
    )
    const messages = (options.questions ?? ["question"]).map((text, i) => ({
      id: `m${i}`,
      seq: i + 1,
      thread: `chat:${chat}`,
      obj: { type: "chat", chat },
      body: { text },
    }))
    const replies: string[] = []
    const env = {
      PATH: cwd,
      HOME: cwd,
      SCP_TOKEN: "test-marker",
      ...options.env,
      get FIXTURE_VERSION() {
        return Array.isArray(version) ? version[replies.length] : version
      },
    }
    const client = {
      close() {},
      async hello() {
        return { token: "resume" }
      },
      async request(method: string, params: { text: string }) {
        if (method === "obj_chat_state") return { state: replies.length === messages.length ? "ended" : "ready" }
        if (method === "inbox") return { messages, next: messages.length }
        if (method === "obj_chat_reply") replies.push(params.text)
        return {}
      },
    }
    const now = () => (options.expireAfter && runs().length >= options.expireAfter ? 60_000 : 0)
    const result = await runChat(input, { connect: async () => client as never, env, now })
    expect(overdue, "the launcher did not stop the slow version check").toBe(false)
    expect(result).toBe(options.expireAfter ? "broker_lost" : "ended")
    expect(replies).toHaveLength(options.expireAfter ? 0 : messages.length)
    return { runs: runs(), replies }
  } finally {
    if (deadline) {
      clearTimeout(deadline)
      stopSlowCheck()
    }
    rmSync(cwd, { force: true, recursive: true })
  }
}
