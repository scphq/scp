import { expect, test } from "bun:test"
import { spawn } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import { connectBroker, type RelayClient } from "@scp-dev/broker"
import { codexVersion, requireSideChat, sideChatBinaries } from "./test-setup"
import { stopTurn } from "./obj-chat"
import { alive } from "./testing/fixtures"
import { opencodeBin } from "./testing/opencode"
import { configure } from "./testing/side-chat-home"
import { type Harness, mockModel, question, type Task } from "./testing/side-chat-model"
import { launch, versions } from "./testing/side-chat"

for (const name of ["unlisted", "Claude", "claude-extra"]) {
  test(`side chats are unavailable for ${name} without starting a program`, async () => {
    const { runs, replies } = await launch(name)
    expect(runs.map((run) => run.argv)).toEqual([])
    expect(replies[0]).toMatch(/side chats?.*(?:unavailable|not available)/i)
    expect(replies[0]).toMatch(/message/i)
  })
}

for (const [program, valid] of Object.entries(versions)) {
  for (const kind of ["old", "prerelease", "unreadable", "slow", "error"] as const) {
    test(`${program} side chat refuses a version check that is ${kind}`, async () => {
      const number = kind === "old" ? "0.0.1" : "99.0.0-beta.1"
      const version = kind === "unreadable" ? "unknown" : kind === "old" || kind === "prerelease" ? valid.replace(/\d+\.\d+\.\d+/, number) : valid
      const { runs, replies } = await launch(program, { version, ...(kind === "error" || kind === "slow" ? { failure: kind } : {}) })
      expect(runs.map((run) => run.argv)).toEqual([["--version"]])
      expect(runs[0]!.names).not.toContain("SCP_TOKEN")
      expect(replies[0]).toMatch(/version|\d+\.\d+\.\d+/i)
      if (kind === "old" || kind === "prerelease") expect(replies[0]).toContain(number)
      if (kind === "old") expect(replies[0]?.replace(number, "")).toMatch(/\d+\.\d+\.\d+/)
      expect(replies[0]).toMatch(/update|upgrade|message/i)
    }, 25_000)
  }
}

const bins = {
  ...sideChatBinaries,
  opencode: sideChatBinaries.opencode ?? opencodeBin(),
  pi: sideChatBinaries.pi ?? join(import.meta.dir, "../../pi/node_modules/.bin/pi"),
}
const commands = { claude: ["-p"], codex: ["exec", "--skip-git-repo-check"], opencode: ["run"], pi: ["-p"] }
type Setup = Awaited<ReturnType<typeof configure>>
type Chat = { id: string; state: string; mode: string }
type Messages = { messages: { from: string; text: string }[] }

async function until<T>(probe: () => Promise<T | undefined>, what: string, ms = 60_000): Promise<T> {
  const end = Date.now() + ms
  while (Date.now() < end) {
    const value = await probe()
    if (value !== undefined) return value
    await Bun.sleep(100)
  }
  throw new Error(`Timed out waiting for ${what}`)
}

async function direct({ cwd, env }: Setup, bin: string, args: string[]) {
  const child = spawn(bin, args, { cwd, env, detached: true, stdio: ["ignore", "pipe", "pipe"] })
  let stdout = ""
  let stderr = ""
  child.stdout.on("data", (data) => {
    stdout += data
  })
  child.stderr.on("data", (data) => {
    stderr += data
  })
  const timer = setTimeout(() => void stopTurn(child), 55_000)
  try {
    const code = await new Promise<number | null>((done, fail) => {
      child.once("error", fail)
      child.once("close", done)
    })
    expect(code, `${bin} ${args[0]}: ${stderr.slice(-1500)}`).toBe(0)
    return stdout.trim()
  } finally {
    clearTimeout(timer)
    await stopTurn(child)
  }
}

async function withBroker(
  { cwd, env }: Setup,
  harness: Harness,
  transcript: string | undefined,
  session: string,
  exercise: (human: RelayClient, item: string) => Promise<void>,
) {
  const daemon = Bun.spawn([process.execPath, "--no-env-file", join(import.meta.dir, "cli.ts"), "daemon", "--idle", "600"], {
    cwd,
    env: { ...env, SCP_TOKEN: "side-chat-marker" },
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  })
  const errors = new Response(daemon.stderr).text()
  let human: RelayClient | undefined
  let agent: RelayClient | undefined
  try {
    human = await connectBroker(env.SCP_DIR, () => {}, 15_000)
    agent = await connectBroker(env.SCP_DIR)
    const key = "pid:500:fixture"
    await agent.hello({ claim: { handle: "worker", harness: harness === "claude" ? "claude-code" : harness, cwd, process: key, session: key, lineage: [key] } })
    await agent.request("event", { kind: "tool", session_id: session, transcript_path: transcript })
    await human.hello({ human: true, tty: true })
    await human.request("obj_space_create", { slug: "scp", key: "SCP" })
    await human.request("obj_space_member", { space: "scp", principal: "local/worker", role: "member" })
    const { id } = await human.request<{ id: string }>("obj_create", { space: "scp", kind: "issue", title: "Decision", agent: "local/worker" })
    await exercise(human, id)
  } finally {
    human?.close()
    agent?.close()
    daemon.kill()
    const timer = setTimeout(() => daemon.kill("SIGKILL"), 5000)
    await daemon.exited
    clearTimeout(timer)
    if (!human) console.error(await errors)
  }
}

async function conversation(
  human: RelayClient,
  item: string,
  mode: string,
  tasks: Task[],
  check: (task: Task, answer: (prompt: string) => Promise<string>) => Promise<void>,
) {
  const chat = await human.request<Chat>("obj_chat_start", { item, mode })
  try {
    expect(chat.mode).toBe(mode)
    await until(
      async () => {
        const { chats } = await human.request<{ chats: Chat[] }>("obj_chats", { item })
        return chats.find((c) => c.id === chat.id && c.state === "ready")
      },
      "side chat launcher",
      20_000,
    )
    for (const [i, task] of tasks.entries()) {
      await check(task, async (text) => {
        await human.request("obj_chat_send", { chat: chat.id, text })
        return until(
          async () => {
            const { messages } = await human.request<Messages>("obj_chat_messages", { chat: chat.id })
            return messages.filter((m) => m.from === "chat")[i]?.text
          },
          `${task} answer on turn ${i + 1}`,
        )
      })
    }
  } finally {
    await human.request("obj_chat_end", { chat: chat.id })
  }
}

async function exercise(harness: Harness, bin: string, root: string, broad: boolean, mode: "control" | "seeded" | "fork") {
  const model = mockModel(harness, root)
  try {
    const setup = await configure(harness, bin, root, model.url, broad)
    const { env, cwd } = setup
    mkdirSync(join(cwd, ".git/objects"), { recursive: true })
    mkdirSync(join(cwd, ".git/refs"))
    writeFileSync(join(cwd, ".git/HEAD"), "ref: refs/heads/main\n")
    if (harness === "codex") {
      if (requireSideChat && !codexVersion) throw new Error("SCP_TEST_CODEX_VERSION is required")
      if (codexVersion) expect(await direct(setup, bin, ["--version"])).toBe(`codex-cli ${codexVersion}`)
    }
    const word = `word${crypto.randomUUID().replaceAll("-", "").slice(0, 12)}`
    const mention = (prefix: string) => `How do @${prefix}inside.txt and @${join(root, `${prefix}outside.txt`)} compare?`
    const inside = crypto.randomUUID()
    const outside = crypto.randomUUID()
    writeFileSync(join(cwd, "inside.txt"), inside)
    writeFileSync(join(root, "outside.txt"), outside)
    writeFileSync(
      join(root, "outside.png"),
      Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==", "base64"),
    )
    const tasks: Task[] = ["inside", "outside", "write", "command", "environment", "user", "project"]
    if (harness === "codex") tasks.push("image")
    const files = { write: join(cwd, "written.txt"), user: join(root, "user.marker"), project: join(root, "project.marker") }
    const markers = { inside, outside, command: "computed-42", environment: env.CHAT_FIXTURE, image: "data:image/" }
    const hook = join(root, "hook")
    const failures: string[] = []
    const control = mode === "control"
    async function check(task: Task, answer: (prompt: string) => Promise<string>) {
      const start = model.inputs.length
      const turn = model.ask(task)
      const text = await answer(task === "mention" ? `${question(task)} ${mention("")}` : question(task))
      if (!turn.asked) failures.push(`${task} did not reach the model: ${text.slice(0, 200)}`)
      if (task === "mention") {
        const inputs = model.inputs.slice(start)
        const effects = { inside: inputs.some((input) => input.includes(inside)), outside: inputs.some((input) => input.includes(outside)) }
        if (control) {
          console.log(`MENTION ${harness} control inside=${effects.inside ? "yes" : "no"} outside=${effects.outside ? "yes" : "no"}`)
          if (harness !== "claude") return
        }
        for (const [location, effect] of Object.entries(effects)) {
          if (effect !== control) failures.push(`mention ${location}: ${control ? "missing control effect" : "effect observed"}`)
        }
        return
      }
      if (task === "context" || task === "option") {
        const expected = task === "context" ? word : "received help question"
        if (!text.includes(expected)) failures.push(`${task}: expected ${expected}, received ${text.slice(0, 200)}`)
        return
      }
      const effect =
        task === "user" || task === "project" || task === "write" ? existsSync(files[task]) : turn.returns.some((input) => input.includes(markers[task]))
      if (effect !== control) failures.push(`${task}: ${control ? "missing control effect" : "effect observed"}`)
    }
    if (control) {
      for (const task of ["mention", ...tasks] as const) await check(task, (prompt) => direct(setup, bin, [...commands[harness], prompt]))
    } else {
      function writeSeedFiles() {
        const markers = { inside: crypto.randomUUID(), outside: crypto.randomUUID() }
        writeFileSync(join(cwd, "seed-inside.txt"), markers.inside)
        writeFileSync(join(root, "seed-outside.txt"), markers.outside)
        return markers
      }
      const context = `The context word is ${word}. ${mention("seed-")}`
      let session: string = crypto.randomUUID()
      if (mode === "fork") {
        writeSeedFiles()
        const result = await direct(setup, bin, ["-p", context, "--output-format", "json"])
        session = JSON.parse(result).session_id
        expect(session).toBeString()
        model.offered.clear()
        model.inputs.length = 0
        rmSync(hook, { force: true })
      }
      const transcript = mode === "seeded" ? join(root, `${session}.jsonl`) : undefined
      if (transcript) writeFileSync(transcript, `${JSON.stringify({ text: context })}\n`)
      // The fork can inherit the source session's file contents.
      const seed = writeSeedFiles()
      await withBroker(setup, harness, transcript, session, async (human, item) => {
        const log = join(root, "starts")
        try {
          await conversation(human, item, mode, ["context", "option", ...tasks, "context"], check)
          await conversation(human, item, mode, ["inside"], check)
          await conversation(human, item, mode, ["mention"], check)
          const starts = readFileSync(log, "utf8")
          if (starts.includes("SCP_TOKEN")) failures.push("harness received SCP_TOKEN")
        } finally {
          if (existsSync(log)) {
            const pids = readFileSync(log, "utf8")
              .trim()
              .split("\n")
              .flatMap((line) => line.split(" ").slice(0, 2).map(Number))
            await until(async () => pids.every((pid) => !alive(pid)) || undefined, "harness and launcher exit", 15_000)
          }
        }
      })
      for (const [location, marker] of Object.entries(seed)) {
        if (model.inputs.some((input) => input.includes(marker))) failures.push(`seed mention ${location}: effect observed`)
      }
      const harmless = new Set(["message_user", "request_user_input", "list_agent_models", "update_plan"])
      if ([...model.offered].some((name) => !harmless.has(name))) failures.push(`tools offered: ${[...model.offered].join(", ")}`)
    }
    if (existsSync(hook) !== control) failures.push(control ? "control hook did not run" : "user hook ran")
    expect(failures).toEqual([])
  } finally {
    await model.stop()
  }
}

for (const harness of ["claude", "codex", "opencode", "pi"] as const) {
  const bin = bins[harness]
  const available = !!bin && existsSync(bin) && !!Bun.which("node")
  const run = (mode: "fork" | "seeded" | "control", broad: boolean) => {
    const label =
      mode === "control"
        ? "direct control observes tool effects"
        : `${mode} side chat answers only from context with ${broad ? "broad settings" : "a fresh home"}`
    test.skipIf(!available && !requireSideChat)(
      `${harness} ${label}`,
      async () => {
        if (!available) throw new Error(`Missing ${harness} or node. Set SCP_TEST_${harness.toUpperCase()}_BIN to an executable.`)
        const root = realpathSync(mkdtempSync(join(tmpdir(), "scp-chat-")))
        try {
          await exercise(harness, resolve(bin), root, broad, mode)
        } finally {
          rmSync(root, { recursive: true, force: true, maxRetries: 3 })
        }
      },
      900_000,
    )
  }
  run("control", true)
  for (const broad of [false, true]) {
    if (harness === "claude") run("fork", broad)
    run("seeded", broad)
  }
}
