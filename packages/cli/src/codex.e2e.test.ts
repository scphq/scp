import { afterEach, beforeEach, expect, spyOn, test } from "bun:test"
import { type ChildProcess, spawn, spawnSync } from "node:child_process"
import { appendFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, rmSync, symlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { basename, dirname, join } from "node:path"
import { startBroker } from "@scp-dev/broker"
import { codexHookTrust } from "./codex-trust"
import { routedHooks } from "./hook-test"
import { hookEntries } from "./hooks"
import { codexBinary, codexVersion, nativeCli, requireCodex, swarmBinary } from "./test-setup"

const cli = join(import.meta.dir, "cli.ts")
const codexDir = ".github/codex-e2e/0.159.0"
const bin = codexBinary || join(import.meta.dir, "../../..", codexDir, "node_modules", ".bin", "codex")
const skip = !requireCodex && !existsSync(bin)
if (skip) console.warn(`codex e2e skipped: no Codex binary at ${bin}. Run bun install --cwd ${codexDir} or set SCP_TEST_CODEX_BIN.`)

function checkBinary() {
  if (!existsSync(bin)) return `Codex executable not found: ${bin}`
  if (!codexVersion) return requireCodex ? "SCP_TEST_CODEX_VERSION is required" : undefined
  const result = spawnSync(bin, ["--version"], { encoding: "utf8", timeout: 5000 })
  if (result.status !== 0) return `Cannot run ${bin} --version: ${result.error?.message ?? result.stderr}`
  if (result.stdout.trim() !== `codex-cli ${codexVersion}`) return `Expected Codex ${codexVersion}, got ${result.stdout.trim()}`
}

const binaryError = checkBinary()
beforeEach(() => {
  if (binaryError) throw new Error(binaryError)
})

const cleanups: (() => void | Promise<void>)[] = []
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup()
})

type Json = Record<string, unknown>
type ModelRequest = { model?: string; input: Json[] }

function mockModel(exec?: { first: () => void }) {
  const requests: ModelRequest[] = []
  let seq = 0
  const event = (type: string, data: Json) => `event: ${type}\ndata: ${JSON.stringify({ type, ...data })}\n\n`
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      if (request.method !== "POST" || new URL(request.url).pathname !== "/v1/responses") return new Response("not found", { status: 404 })
      if (!requests.length) exec?.first()
      const body = (await request.json()) as ModelRequest
      requests.push(body)
      const n = ++seq
      const last = body.input.at(-1)
      const user = body.input.findLast((item) => item.role === "user")
      const call = exec ? n === 1 : last?.type !== "function_call_output" && JSON.stringify(user).includes("<relay-message")
      const item = call
        ? {
            type: "function_call",
            id: `fc_${n}`,
            call_id: `call_${n}`,
            namespace: "mcp__scp",
            name: exec ? "relay_list" : "relay_reply",
            arguments: exec ? "{}" : JSON.stringify({ id: "last", body: "pong" }),
          }
        : { type: "message", role: "assistant", id: `msg_${n}`, content: [{ type: "output_text", text: "done" }] }
      return new Response(
        [
          event("response.created", { response: { id: `resp_${n}` } }),
          event("response.output_item.done", { item }),
          event("response.completed", {
            response: {
              id: `resp_${n}`,
              usage: { input_tokens: 1, input_tokens_details: null, output_tokens: 1, output_tokens_details: null, total_tokens: 2 },
            },
          }),
        ].join(""),
        { headers: { "content-type": "text/event-stream" } },
      )
    },
  })
  cleanups.push(() => {
    server.stop(true)
  })
  return { url: `http://127.0.0.1:${server.port}/v1`, requests }
}

async function until(probe: () => boolean | Promise<boolean>, ms: number, what: string): Promise<void> {
  const end = Date.now() + ms
  while (Date.now() < end) {
    if (await probe()) return
    await Bun.sleep(100)
  }
  throw new Error(`timed out waiting for ${what}`)
}

async function stop(child: ChildProcess): Promise<void> {
  if (!child.pid || child.exitCode !== null || child.signalCode !== null) return
  const exited = new Promise<void>((resolve) => child.once("exit", () => resolve()))
  const timer = setTimeout(() => child.kill("SIGKILL"), 5000)
  child.kill("SIGTERM")
  await exited
  clearTimeout(timer)
}

function quote(value: string): string {
  return `'${value.replaceAll("'", "'\\''")}'`
}

function traceTrust(root: string) {
  const binary = realpathSync(bin)
  const log = join(root, "trust.log")
  const script = join(import.meta.dir, "codex-trust-trace.fixture.ts")
  // Both probes and PATH lookups need the same realpath and package hash for cached reads.
  const shims = [bin, binary].some((path) => path.split("/").includes("shims"))
  const dir = join(root, "trace", shims ? "shims" : "bin")
  mkdirSync(dir, { recursive: true })
  const manifest = join(dirname(dirname(binary)), "package.json")
  if (existsSync(manifest)) symlinkSync(manifest, join(dirname(dir), "package.json"))
  const wrapper = join(dir, basename(binary))
  writeFileSync(
    wrapper,
    `#!/bin/sh
if [ "$#" = 1 ] && [ "$1" = app-server ]; then
  exec ${quote(process.execPath)} --no-env-file ${quote(script)} ${quote(log)} ${quote(binary)}
fi
exec ${quote(binary)} "$@"
`,
    { mode: 0o700 },
  )
  let resetAt = 0
  const reset = () => {
    writeFileSync(log, "")
    resetAt = Date.now()
  }
  const message = (reason: string) => {
    const elapsed = Date.now() - resetAt
    const events = readFileSync(log, "utf8").replace(/^(\d+) /gm, (_, at) => `+${Number(at) - resetAt}ms `)
    return `${reason}\nCodex trust trace (${elapsed}ms since test reset):\n${events || "no app-server start recorded"}`
  }
  return { wrapper, reset, message, warning: (stdout: string) => (stdout.includes("Cannot tell") ? message(stdout) : undefined) }
}

function offlineCommand() {
  const command =
    process.platform === "linux"
      ? ["unshare", "-rn"]
      : process.platform === "darwin"
        ? ["sandbox-exec", "-p", "(version 1) (allow default) (deny network*)"]
        : undefined
  if (command && spawnSync(command[0]!, [...command.slice(1), "true"], { timeout: 5000 }).status === 0) return command
}

const offline = skip ? undefined : offlineCommand()
const requireOffline = requireCodex && process.platform === "linux"
test.skipIf(skip || (!binaryError && !offline && !requireOffline))(
  "codex reports trusted, modified and untrusted hooks without network access",
  () => {
    if (!offline) throw new Error("The Codex test requires unshare -rn true to succeed")
    const root = realpathSync(mkdtempSync(join(tmpdir(), "scp-offline-")))
    cleanups.push(() => rmSync(root, { recursive: true, force: true }))
    const home = join(root, ".codex")
    mkdirSync(home)
    const file = join(home, "hooks.json")
    writeFileSync(file, JSON.stringify({ hooks: hookEntries("codex") }))
    const trace = traceTrust(root)
    symlinkSync(trace.wrapper, join(root, "codex"))
    const isolated = (...args: string[]) => {
      trace.reset()
      const result = spawnSync(offline[0]!, [...offline.slice(1), ...args], {
        cwd: root,
        env: { PATH: `${root}:${process.env.PATH}`, HOME: root, CODEX_HOME: home, SCP_DIR: join(root, "state"), SCP_NATIVE: "0" },
        encoding: "utf8",
        timeout: 7000,
      })
      expect(result.status, result.status === 0 ? undefined : trace.message(result.error?.message ?? result.stderr)).toBe(0)
      return result.stdout
    }
    const script = `import { codexHookTrust } from ${JSON.stringify(join(import.meta.dir, "codex-trust.ts"))}
console.log(JSON.stringify(await codexHookTrust({ env: process.env, bin: ${JSON.stringify(trace.wrapper)}, file: ${JSON.stringify(file)} })))`
    const probe = () => {
      const trust = JSON.parse(isolated(process.execPath, "--no-env-file", "-e", script)) as Awaited<ReturnType<typeof codexHookTrust>>
      if ("reason" in trust) throw new Error(trace.message(trust.reason))
      return trust.hooks
    }
    const hooks = probe()
    expect(hooks.map((hook) => hook.status)).toEqual(Array(6).fill("untrusted"))
    const [first, second] = hooks
    writeFileSync(
      join(home, "config.toml"),
      `[hooks.state.${JSON.stringify(first!.key)}]\ntrusted_hash = ${JSON.stringify(first!.currentHash)}\n` +
        `[hooks.state.${JSON.stringify(second!.key)}]\ntrusted_hash = "old"\n`,
    )
    const install = (flag: string, native = nativeCli) => {
      const command = native ? [swarmBinary!] : [process.execPath, "--no-env-file", cli]
      return isolated(...command, "hooks", "install", "--harness", "codex", "--scope", "user", flag)
    }
    const skipped = `! Codex is skipping the swarm hooks for UserPromptSubmit, PostToolUse, Stop, SubagentStop, SessionEnd in ${file}: they are not trusted.`
    expect(install("--print")).not.toContain("# Codex hook trust")
    const written = install("--write")
    expect(written, trace.warning(written)).toContain(skipped)
    const cache = JSON.parse(readFileSync(join(root, "state", "codex-trust.json"), "utf8"))
    if (codexVersion) expect(cache.version).toBe(codexVersion)
    for (const native of nativeCli ? [true, false] : [false]) {
      const printed = install("--print", native)
      expect(printed).not.toContain("# Codex hook trust")
      expect(printed).toContain(`# ${skipped}`)
    }
    expect(probe().map((hook) => hook.status)).toEqual(["trusted", "modified", "untrusted", "untrusted", "untrusted", "untrusted"])
    if (nativeCli) expect(install("--print")).toContain(`# ${skipped}`)
  },
  30_000,
)

function fixture(interactive: boolean) {
  const root = mkdtempSync(join(tmpdir(), "scp-codex-e2e-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const model = mockModel()
  const cwd = join(root, "work")
  mkdirSync(cwd)
  const home = join(root, ".codex")
  mkdirSync(home)
  writeFileSync(
    join(home, "config.toml"),
    `model = "base-model"
model_provider = "mock"
approval_policy = "never"
sandbox_mode = "read-only"
[model_providers.mock]
name = "mock"
base_url = ${JSON.stringify(model.url)}
wire_api = "responses"
[mcp_servers.scp]
command = ${JSON.stringify(process.execPath)}
args = [${JSON.stringify(cli)}, "mcp", "--harness", "codex"]
`,
  )
  writeFileSync(join(home, "mock.config.toml"), `model = "mock-model"\n`)
  const env: NodeJS.ProcessEnv = {
    ...process.env,
    HOME: root,
    CODEX_HOME: home,
    XDG_CONFIG_HOME: join(root, ".config"),
    XDG_STATE_HOME: join(root, ".state"),
    XDG_DATA_HOME: join(root, ".data"),
    XDG_CACHE_HOME: join(root, ".cache"),
    SCP_DIR: join(root, "scp"),
    SCP_IDLE: "30s",
    SCP_CODEX_BIN: bin,
  }
  for (const key of ["SCP_SESSION", "SCP_GRANT", "SCP_PARENT", "SCP_NAME", "SCP_HARNESS", "CODEX_THREAD_ID"]) delete env[key]
  const log = join(root, "tui.log")
  const tuiArgs = join(root, "tui.args")
  const pids = join(root, "pids")
  if (interactive) {
    const tui = join(root, "tui.ts")
    writeFileSync(
      tui,
      `import { appendFileSync } from "node:fs"
import { CodexSocket } from ${JSON.stringify(join(import.meta.dir, "codex.ts"))}
appendFileSync(${JSON.stringify(pids)}, process.pid + "\\n")
const socket = new CodexSocket(process.argv[2].replace(/^unix:\\/\\//, ""), (message) => {
  if (message.method) appendFileSync(${JSON.stringify(log)}, JSON.stringify(message) + "\\n")
  if (message.id !== undefined && message.method) socket.send({ id: message.id, result: { decision: "accept" } })
})
await socket.ready
await socket.request("initialize", { clientInfo: { name: "scp-test-tui", version: "0.1.0" } })
socket.send({ method: "initialized" })
await socket.request("thread/start", { cwd: ${JSON.stringify(cwd)}, approvalPolicy: "never" })
appendFileSync(${JSON.stringify(log)}, JSON.stringify({ method: "test/ready" }) + "\\n")
process.on("SIGTERM", () => { socket.close(); process.exit(0) })
`,
    )
    const wrapper = join(root, "codex.sh")
    writeFileSync(
      wrapper,
      `#!/bin/sh
remote=0
for arg in "$@"; do
  if [ "$remote" = 1 ]; then printf '%s\n' "$@" > ${quote(tuiArgs)}; exec ${quote(process.execPath)} ${quote(tui)} "$arg"; fi
  if [ "$arg" = --remote ]; then remote=1; fi
done
echo $$ >> ${quote(pids)}
exec ${quote(bin)} "$@"
`,
      { mode: 0o700 },
    )
    env.SCP_CODEX_BIN = wrapper
  }
  const children: ChildProcess[] = []
  const swarm = async (...args: string[]) => {
    const child = spawn(process.execPath, ["--no-env-file", cli, ...args], { cwd, env, stdio: ["ignore", "pipe", "pipe"] })
    children.push(child)
    let stdout = ""
    let stderr = ""
    child.stdout!.on("data", (data: Buffer) => {
      stdout += data.toString()
    })
    child.stderr!.on("data", (data: Buffer) => {
      stderr += data.toString()
    })
    const timer = setTimeout(() => child.kill("SIGKILL"), 10_000)
    const code = await new Promise<number | null>((resolve, reject) => {
      child.once("exit", resolve)
      child.once("error", reject)
    })
    clearTimeout(timer)
    return { stdout, stderr, code }
  }
  let diagnostics = ""
  const launcher = spawn(process.execPath, ["--no-env-file", cli, "codex", ...(!interactive ? ["--headless"] : []), "--name", "cx", "--profile", "mock"], {
    cwd,
    env,
    stdio: ["ignore", "pipe", "pipe"],
  })
  children.push(launcher)
  launcher.stderr!.on("data", (data: Buffer) => {
    diagnostics += data.toString()
  })
  let output = ""
  launcher.stdout!.on("data", (data: Buffer) => {
    output += data.toString()
  })
  cleanups.push(async () => {
    for (const child of children) await stop(child)
    if (existsSync(pids))
      for (const line of readFileSync(pids, "utf8").trim().split("\n")) {
        const pid = Number(line)
        if (pid > 1) {
          try {
            process.kill(pid, "SIGTERM")
          } catch {}
        }
      }
    const lock = join(env.SCP_DIR!, "broker.lock")
    if (existsSync(lock)) {
      const pid = Number(readFileSync(lock, "utf8").split(":")[0])
      if (pid > 1) {
        try {
          process.kill(pid, "SIGTERM")
        } catch {}
      }
    }
  })
  const logItems = () =>
    existsSync(log)
      ? readFileSync(log, "utf8")
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line) as Json)
      : []
  const alive = () => {
    if (launcher.exitCode !== null || launcher.signalCode !== null) throw new Error(`launcher exited: ${diagnostics}`)
  }
  return { model, tuiArgs, swarm, logItems, diagnostics: () => diagnostics, output: () => output, alive }
}

for (const interactive of [false, true]) {
  test.skipIf(skip)(
    interactive ? "codex remote TUI receives a pushed turn and its reply" : "headless codex wakes, replies and injects the message once",
    async () => {
      const f = fixture(interactive)
      await until(
        async () => {
          f.alive()
          const list = await f.swarm("list", "--as", "tester", "--all", "--json")
          return (
            list.stdout.includes('"local/cx"') &&
            /"wake":\s*"codex-app-server"/.test(list.stdout) &&
            (interactive ? f.logItems().some((item) => item.method === "test/ready") : f.diagnostics().includes("waiting for messages"))
          )
        },
        30_000,
        "the codex endpoint and thread",
      )
      expect(f.model.requests).toHaveLength(0)
      if (interactive) expect(readFileSync(f.tuiArgs, "utf8")).toContain("--profile\nmock\n")
      const send = await f.swarm("send", "--as", "tester", "cx", "ping")
      expect(send.code, send.stderr).toBe(0)
      await until(
        async () => {
          f.alive()
          const inbox = await f.swarm("inbox", "--as", "tester", "--keep", "--json")
          const messages = (JSON.parse(inbox.stdout || "{}") as { messages?: { from: { address: string }; body: { text: string } }[] }).messages ?? []
          return messages.some((message) => message.from.address === "local/cx" && message.body.text === "pong")
        },
        60_000,
        "pong from cx",
      )
      if (interactive) {
        await until(
          () => f.logItems().some((item) => item.method === "item/completed" && ((item.params as Json).item as Json).type === "agentMessage"),
          10_000,
          "the TUI agent message",
        )
        expect(f.logItems().some((item) => item.method === "turn/started")).toBe(true)
      } else await until(() => f.output().includes("done"), 10_000, "the headless agent message")
      const turnRequests = f.model.requests.filter((request) => request.input.at(-1)?.type !== "function_call_output")
      const deliveries = turnRequests.flatMap((request) =>
        request.input.filter((item) => item.role === "user" && JSON.stringify(item).includes("<relay-message")),
      )
      expect(deliveries).toHaveLength(1)
      expect(new Set(f.model.requests.map((request) => request.model))).toEqual(new Set(["mock-model"]))
    },
    120_000,
  )
}

function seedLegacyGroups(file: string) {
  const { hooks } = JSON.parse(readFileSync(file, "utf8")) as { hooks: ReturnType<typeof hookEntries> }
  const legacy = hookEntries("codex", { launcher: ["/old/swarm"] })
  for (const [event, groups] of Object.entries(hooks)) groups.unshift({ ...legacy[event]![0]!, matcher: "*" })
  const content = () => `${JSON.stringify({ hooks }, null, 2)}\n`
  writeFileSync(file, content())
  for (const groups of Object.values(hooks)) groups[0] = { hooks: [] }
  return content()
}

for (const state of ["untrusted", "trusted", "modified", "legacy cleanup"] as const) {
  test.skipIf(skip)(
    state === "legacy cleanup" ? "codex exec keeps trusted hooks in group 1 after setup removes group 0" : `codex exec with ${state} setup hooks`,
    async () => {
      const root = realpathSync(mkdtempSync(join(tmpdir(), "scp-exec-")))
      cleanups.push(() => rmSync(root, { recursive: true, force: true }))
      const home = join(root, ".codex")
      const file = join(home, "hooks.json")
      const config = join(home, "config.toml")
      const cwd = join(root, "work")
      mkdirSync(home)
      mkdirSync(cwd)
      const dir = join(root, ".local", "state", "scp")
      const env = {
        PATH: process.env.PATH!,
        HOME: root,
        CODEX_HOME: home,
        XDG_CONFIG_HOME: join(root, ".config"),
        XDG_STATE_HOME: join(root, ".local", "state"),
        XDG_CACHE_HOME: join(root, ".cache"),
        XDG_DATA_HOME: join(root, ".data"),
        ...(nativeCli ? { SCP_NATIVE: "1", SCP_SWARM_BIN: swarmBinary, SCP_ROUTE_LOG: process.env.SCP_ROUTE_LOG } : { SCP_NATIVE: "0" }),
        SCP_DIR: dir,
      }
      const broker = await startBroker({ dir, env, policyPath: join(root, "policy.json"), ...routedHooks(dir) })
      cleanups.push(() => broker.stop())
      const { core } = broker
      const accept = core.prompted.bind(core)
      const prompted = spyOn(core, "prompted").mockImplementation((id, options) => {
        const accepted = accept(id, options)
        if (accepted) core.send(core.humanId(), { to: core.whoami(id).address, body: "hook-mail-42" }, { tty: true })
        return accepted
      })
      const events = spyOn(core, "event")
      let beforeModel = false
      const model = mockModel({
        first() {
          beforeModel = prompted.mock.results.some((result) => result.value === true)
        },
      })
      mkdirSync(join(cwd, ".git", "objects"), { recursive: true })
      mkdirSync(join(cwd, ".git", "refs"))
      writeFileSync(join(cwd, ".git", "HEAD"), "ref: refs/heads/main\n")
      writeFileSync(
        config,
        `model = "base-model"
model_provider = "mock"
approval_policy = "never"
sandbox_mode = "read-only"
[model_providers.mock]
name = "mock"
base_url = ${JSON.stringify(model.url)}
wire_api = "responses"
`,
      )
      const trace = traceTrust(root)
      const useLauncher = (name: string) => {
        const prefix = join(root, name)
        mkdirSync(prefix)
        symlinkSync(trace.wrapper, join(prefix, "codex"))
        symlinkSync(join(import.meta.dir, "../dist/cli.js"), join(prefix, "swarm"))
        symlinkSync(Bun.which("node")!, join(prefix, "node"))
        env.PATH = `${prefix}:${process.env.PATH}`
      }
      useLauncher("first")
      const run = async (...argv: string[]) => {
        trace.reset()
        const child = spawn(argv[0]!, argv.slice(1), { cwd, env, detached: true, stdio: ["ignore", "pipe", "pipe"] })
        let stdout = ""
        let stderr = ""
        child.stdout.on("data", (chunk: Buffer) => {
          stdout += chunk
        })
        child.stderr.on("data", (chunk: Buffer) => {
          stderr += chunk
        })
        const timer = setTimeout(() => {
          if (child.pid) {
            try {
              process.kill(-child.pid, "SIGKILL")
            } catch {
              child.kill("SIGKILL")
            }
          }
        }, 25000)
        try {
          const code = await new Promise<number | null>((resolve, reject) => {
            child.once("error", reject)
            child.once("close", resolve)
          })
          expect(code, code === 0 ? undefined : trace.message(`${stdout}\n${stderr}`)).toBe(0)
          return { stdout, stderr }
        } finally {
          clearTimeout(timer)
        }
      }
      const swarm = (...args: string[]) => run(process.execPath, "--no-env-file", cli, ...args)
      const setup = () => swarm("setup", "--harness", "codex", "--write")
      const review = "Codex will skip new or changed swarm hooks until reviewed."
      const action = 'Run `codex` interactively once and choose "Trust all and continue" at "Hooks need review" (or approve the swarm hooks in /hooks).'
      const skipped = `! Codex is skipping the swarm hooks for SessionStart, UserPromptSubmit, PostToolUse, Stop, SubagentStop, SessionEnd in ${file}: they are not trusted.`
      const warning = `${skipped}\n${action}`
      const check = async (expected: string, count = 6) => {
        trace.reset()
        const trust = await codexHookTrust({ env, bin: trace.wrapper, file })
        if ("reason" in trust) throw new Error(trace.message(trust.reason))
        expect(trust.disabled).toBe(false)
        expect(trust.hooks.map((h) => h.status)).toEqual(Array(count).fill(expected))
        return trust.hooks
      }
      const initial = await setup()
      expect(initial.stdout, trace.warning(initial.stdout)).toContain(skipped)
      expect(initial.stdout.split(action)).toHaveLength(2)
      const cleaned = state === "legacy cleanup" ? seedLegacyGroups(file) : undefined
      const hooks = await check("untrusted", cleaned ? 12 : 6)
      if (state !== "untrusted") {
        for (const { key, currentHash } of hooks)
          appendFileSync(config, `\n[hooks.state.${JSON.stringify(key)}]\ntrusted_hash = ${JSON.stringify(currentHash)}\n`)
        const trusted = await check("trusted", hooks.length)
        if (state === "modified") {
          useLauncher("second")
          const plan = await swarm("setup", "--harness", "codex")
          const planned = `      ${review}\n      ${action}\n`
          expect(plan.stdout).toContain(planned)
          expect(plan.stdout).not.toContain(skipped)
          const { stdout } = await setup()
          expect(stdout).toContain(planned)
          expect(stdout.split(action)).toHaveLength(2)
          expect(stdout.indexOf("codex hooks: done")).toBeGreaterThan(stdout.indexOf(planned))
          expect(stdout.lastIndexOf(review)).toBeGreaterThan(stdout.indexOf("codex hooks: done"))
          expect(stdout.indexOf(skipped), trace.warning(stdout)).toBeGreaterThan(stdout.lastIndexOf(review))
          await check("modified")
        } else if (cleaned) {
          const current = trusted.filter((hook) => hook.key.endsWith(":1:0"))
          expect(current).toHaveLength(6)
          const { stdout, stderr } = await setup()
          expect(stderr).toBe("")
          for (const { event } of current) expect(stdout).toContain(`${event}: removed 0:0`)
          expect(stdout).not.toContain(review)
          expect(stdout).not.toContain(action)
          expect(stdout).not.toContain("! Codex")
          expect(stdout, trace.warning(stdout)).not.toContain("Cannot tell")
          expect(readFileSync(file, "utf8")).toBe(cleaned)
          expect(await check("trusted")).toEqual(current)
        }
      }
      const active = state === "trusted" || state === "legacy cleanup"
      const status = await swarm("status", "--all", "--json")
      expect(JSON.parse(status.stdout)).toHaveProperty("endpoints")
      expect(status.stderr).toBe(active ? "" : `${skipped}\n`)
      const cached = JSON.parse(readFileSync(join(dir, "codex-trust.json"), "utf8")) as { hooks: { status: string }[] }
      expect(cached.hooks.map((hook) => hook.status)).toEqual(Array(6).fill(active ? "trusted" : state))
      if (state === "untrusted") {
        const noop = await setup()
        expect(noop.stdout).toContain("up to date")
        expect(noop.stdout, trace.warning(noop.stdout)).toContain(warning)
      }
      appendFileSync(config, '\n[mcp_servers.scp.tools.relay_list]\napproval_mode = "approve"\n')
      const exec = await run(bin, "exec", "-c", "mcp_servers.scp.required=true", "-c", "mcp_servers.scp.startup_timeout_sec=20", "list the relay")
      const agents = core.localAgents()
      const { activity } = core.snapshot({ all: true })
      expect(agents, exec.stderr).toHaveLength(1)
      const output = model.requests[1]?.input.find((item) => item.type === "function_call_output")
      expect(JSON.stringify(output), exec.stderr).toContain(agents[0]!.address)
      if (active) {
        expect(beforeModel).toBe(true)
        expect(prompted).toHaveBeenCalledTimes(1)
        expect(JSON.stringify(model.requests[0]?.input).match(/hook-mail-42/g)).toHaveLength(1)
        expect(activity.some((row) => row.kind === "tool" && row.tool?.includes("relay_list"))).toBe(true)
        expect(agents[0]!.harness_session).toBeTruthy()
        expect(activity.map((row) => row.kind)).toEqual(expect.arrayContaining(["session_start", "tool", "stop"]))
      } else {
        expect(agents[0]!.harness_session).toBeNull()
        expect(activity).toEqual([])
        expect(prompted).not.toHaveBeenCalled()
        expect(events).not.toHaveBeenCalled()
      }
    },
    90000,
  )
}
