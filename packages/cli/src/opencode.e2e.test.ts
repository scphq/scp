import { afterEach, expect, test } from "bun:test"
import { type ChildProcess, spawn, spawnSync } from "node:child_process"
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { createRequire } from "node:module"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"

const cli = join(import.meta.dir, "cli.ts")

/** the OpenCode binary of the opencode-ai devDependency's platform package, which its skipped postinstall would have linked */
function opencodeBin(): string | undefined {
  try {
    const wrapper = createRequire(import.meta.path).resolve("opencode-ai/package.json")
    const os = process.platform === "win32" ? "windows" : process.platform
    for (const name of [`opencode-${os}-${process.arch}`, `opencode-${os}-${process.arch}-baseline`, `opencode-${os}-${process.arch}-musl`]) {
      try {
        const bin = join(dirname(createRequire(wrapper).resolve(`${name}/package.json`)), "bin", "opencode")
        if (existsSync(bin)) return bin
      } catch {}
    }
  } catch {}
  return undefined
}

const bin = opencodeBin()

/**
 * marks `dir`'s @opencode-ai/plugin as installed: OpenCode otherwise installs it, with its peer dependencies, into a config directory with
 * plugins before the first session can start, in process, taking minutes and gigabytes resident; the scp plugin imports none of it
 */
function lockPluginDependency(dir: string) {
  const dependencies = { "@opencode-ai/plugin": "*" }
  mkdirSync(join(dir, "node_modules"), { recursive: true })
  writeFileSync(join(dir, "package.json"), JSON.stringify({ dependencies }))
  writeFileSync(join(dir, "package-lock.json"), JSON.stringify({ lockfileVersion: 3, packages: { "": { dependencies } } }))
}

const cleanups: (() => void | Promise<void>)[] = []
afterEach(async () => {
  for (const fn of cleanups.splice(0)) await fn()
}, 60_000)

/** the server's resident memory cap: past it the server is killed, so a runaway fails this test instead of starving the machine */
const SERVER_RSS_KB = 2 * 1024 * 1024
let overrun: string | undefined

/** SIGTERM, then SIGKILL after `graceMs`; resolves once `child` has exited */
async function stop(child: ChildProcess, graceMs = 5000): Promise<void> {
  if (child.exitCode !== null || child.signalCode !== null) return
  const exited = new Promise<void>((resolve) => child.once("exit", () => resolve()))
  child.kill("SIGTERM")
  const timer = setTimeout(() => child.kill("SIGKILL"), graceMs)
  await exited
  clearTimeout(timer)
}

/** kills `child` once its resident memory passes {@link SERVER_RSS_KB}; returns the watcher's stop */
function capMemory(child: ChildProcess): () => void {
  const timer = setInterval(() => {
    if (!child.pid || child.exitCode !== null || child.signalCode !== null) return
    const rss = Number(spawnSync("ps", ["-o", "rss=", "-p", String(child.pid)], { encoding: "utf8" }).stdout.trim())
    if (rss > SERVER_RSS_KB) {
      overrun = `opencode serve passed ${SERVER_RSS_KB} KiB resident (${rss} KiB) and was killed`
      child.kill("SIGKILL")
    }
  }, 1000)
  return () => clearInterval(timer)
}

type Chat = { messages: { role: string; content?: unknown }[]; tools?: { function?: { name?: string } }[] }

/** an OpenAI-compatible chat endpoint: a turn with the relay tools answers by calling relay_reply, then ends; any other call gets plain text */
function mockModel() {
  const requests: Chat[] = []
  const chunk = (delta: Record<string, unknown>, finish: string | null = null) =>
    `data: ${JSON.stringify({ id: "c", object: "chat.completion.chunk", created: 0, model: "mock", choices: [{ index: 0, delta, finish_reason: finish }] })}\n\n`
  const server = Bun.serve({
    port: 0,
    hostname: "127.0.0.1",
    async fetch(request) {
      const body = (await request.json()) as Chat
      const reply = body.tools?.map((tool) => tool.function?.name).find((name) => name?.endsWith("relay_reply"))
      if (reply) requests.push(body)
      const last = body.messages[body.messages.length - 1]
      const sse =
        reply && last?.role !== "tool"
          ? [
              chunk({
                role: "assistant",
                tool_calls: [{ index: 0, id: "call_1", type: "function", function: { name: reply, arguments: JSON.stringify({ id: "last", body: "pong" }) } }],
              }),
              chunk({}, "tool_calls"),
            ]
          : [chunk({ role: "assistant", content: reply ? "replied" : "a title" }), chunk({}, "stop")]
      return new Response(`${sse.join("")}data: [DONE]\n\n`, { headers: { "content-type": "text/event-stream" } })
    },
  })
  return { url: `http://127.0.0.1:${server.port}/v1`, requests, stop: () => server.stop(true) }
}

async function until<T>(probe: () => T | undefined | Promise<T | undefined>, ms: number, what: string): Promise<T> {
  const end = Date.now() + ms
  while (Date.now() < end) {
    if (overrun) throw new Error(overrun)
    const value = await probe()
    if (value !== undefined) return value
    await Bun.sleep(200)
  }
  throw new Error(`timed out waiting for ${what}`)
}

async function turn(opened: boolean) {
  const root = mkdtempSync(join(tmpdir(), "scp-opencode-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const model = mockModel()
  cleanups.push(model.stop)
  const project = join(root, "project")
  const tools = join(root, "bin")
  mkdirSync(project, { recursive: true })
  mkdirSync(tools, { recursive: true })
  writeFileSync(join(tools, "swarm"), `#!/bin/sh\nexec ${JSON.stringify(process.execPath)} ${JSON.stringify(cli)} "$@"\n`)
  chmodSync(join(tools, "swarm"), 0o755)
  const config = join(root, ".config")
  mkdirSync(join(config, "opencode"), { recursive: true })
  writeFileSync(
    join(config, "opencode", "opencode.json"),
    JSON.stringify({
      $schema: "https://opencode.ai/config.json",
      model: "mock/mock",
      provider: {
        mock: { npm: "@ai-sdk/openai-compatible", name: "Mock", options: { baseURL: model.url, apiKey: "none" }, models: { mock: { name: "mock" } } },
      },
      mcp: { scp: { type: "local", command: ["swarm", "mcp", "--harness", "opencode"], enabled: true } },
    }),
  )
  lockPluginDependency(join(config, "opencode"))
  const env: Record<string, string> = {
    ...(process.env as Record<string, string>),
    PATH: `${tools}:${process.env.PATH ?? ""}`,
    HOME: root,
    XDG_CONFIG_HOME: config,
    XDG_STATE_HOME: join(root, ".local", "state"),
    XDG_DATA_HOME: join(root, ".local", "share"),
    XDG_CACHE_HOME: join(root, ".cache"),
    OPENCODE_DISABLE_AUTOUPDATE: "1",
    OPENCODE_DISABLE_MODELS_FETCH: "1",
    OPENCODE_DISABLE_DEFAULT_PLUGINS: "1",
    OPENCODE_DISABLE_LSP_DOWNLOAD: "1",
    SCP_DIR: join(root, "scp"),
    SCP_IDLE: "60s",
  }
  for (const key of ["SCP_NAME", "SCP_SESSION", "SCP_GRANT", "SCP_PARENT", "SCP_HARNESS", "SCP_TRANSPORT", "SCP_WAKE", "OPENCODE"]) delete env[key]
  const swarm = (...args: string[]) => spawnSync(process.execPath, [cli, ...args], { env, cwd: root, encoding: "utf8", timeout: 30_000 })
  expect(swarm("hooks", "install", "--harness", "opencode", "--scope", "user", "--write").status).toBe(0)
  expect(existsSync(join(config, "opencode", "plugin", "scp.ts"))).toBe(true)

  overrun = undefined
  const server = spawn(bin!, ["serve", "--port", "0", "--hostname", "127.0.0.1"], {
    cwd: project,
    env: { ...env, SCP_NAME: "ocdemo" },
    stdio: ["ignore", "pipe", "ignore"],
  })
  const uncap = capMemory(server)
  cleanups.push(async () => {
    uncap()
    await stop(server)
    swarm("daemon", "stop")
  })
  let out = ""
  server.stdout!.on("data", (data) => (out += String(data)))
  const base = await until(() => /listening on (http:\/\/\S+)/.exec(out)?.[1], 60_000, "opencode serve")
  if (opened) {
    const session = (await (await fetch(`${base}/session`, { method: "POST", headers: { "content-type": "application/json" }, body: "{}" })).json()) as {
      id: string
    }
    expect(session.id).toBeString()
  } else expect((await fetch(`${base}/session`)).ok).toBe(true)
  type Listed = { address: string; harness: string; wake: string | null }
  const endpoint = () => JSON.parse(swarm("list", "--as", "tester", "--json").stdout || "[]") as Listed[] | { endpoints?: Listed[] }
  const ocdemo = () => {
    const listed = endpoint()
    return (Array.isArray(listed) ? listed : (listed.endpoints ?? [])).find((e) => e.address === "local/ocdemo")
  }
  await until(() => (ocdemo()?.wake === "opencode-plugin" ? true : undefined), 30_000, "the opencode endpoint, wake on")
  expect(ocdemo()?.harness).toBe("opencode")
  await Bun.sleep(1500)
  expect(model.requests.length).toBe(0)

  expect(swarm("send", "--as", "tester", "ocdemo", "ping").status).toBe(0)
  const replies = () =>
    (
      JSON.parse(swarm("inbox", "--as", "tester", "--json", "--keep").stdout || "{}") as {
        messages?: { from: { address: string }; body: { text: string } }[]
      }
    ).messages?.filter((message) => message.from.address === "local/ocdemo" && message.body.text === "pong").length ?? 0
  await until(() => (replies() >= 1 ? true : undefined), 60_000, "the reply")
  const last = JSON.stringify(model.requests[model.requests.length - 1]!.messages)
  expect(last).toContain("ping")
  expect(last.split("<relay-message").length - 1).toBe(1)
}

test.skipIf(!bin)(
  "a message to an idle OpenCode session wakes it to run a turn and reply, shown once (skipped without the opencode-ai devDependency)",
  () => turn(true),
  180_000,
)

test.skipIf(!bin)(
  "a message to an OpenCode server with no session yet opens one to run a turn and reply, shown once (skipped without the opencode-ai devDependency)",
  () => turn(false),
  180_000,
)
