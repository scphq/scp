import { spawn } from "node:child_process"
import { existsSync, mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync, statSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join, resolve } from "node:path"
import { privateDir, relayDir } from "@scp-dev/broker"
import { CLI_NAME } from "@scp-dev/core"
import { parse, stringify } from "smol-toml"
import { CODEX_ACTION } from "./codex-hooks"
import { ours } from "./hooks"
import { hooksTarget } from "./install"
import { launcher } from "./launcher"
import { detectHarnesses, launcherPrefixes, relaySetup, type SetupDeps, type SetupOptions, whichOnPath } from "./setup"

type Json = Record<string, unknown>
type Options = {
  env: NodeJS.ProcessEnv
  file: string
  bin: string | undefined
  prefixes?: string[]
  cached?: boolean
}
type Installed = { event: string; suffix: string; command: string }
const statuses = ["trusted", "modified", "untrusted", "managed"] as const
type Hook = { event: string; key: string; status: (typeof statuses)[number] | "disabled"; currentHash?: string }
type Trust = { hooks: Hook[]; disabled: boolean } | { reason: string; disabled: boolean }

const object = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value)
const malformed = "malformed hooks/list reply"
class ProbeError extends Error {}

function installed(text: string, prefixes: string[]): Installed[] {
  const { hooks } = JSON.parse(text) as Json
  const result: Installed[] = []
  if (!object(hooks)) return result
  for (const [event, groups] of Object.entries(hooks)) {
    if (!Array.isArray(groups)) continue
    for (const [i, group] of groups.entries()) {
      if (!object(group) || !Array.isArray(group.hooks)) continue
      for (const [j, handler] of group.hooks.entries()) {
        if (!object(handler) || typeof handler.command !== "string" || !ours(handler, prefixes)) continue
        const name = event.replace(/([a-z])([A-Z])/g, "$1_$2").toLowerCase()
        result.push({ event, suffix: `:${name}:${i}:${j}`, command: handler.command })
      }
    }
  }
  return result
}

function scratchConfig(config: Json, file: string, scratch: string): string {
  const state = object(config.hooks) ? config.hooks.state : undefined
  if (state === undefined) return ""
  if (!object(state)) throw new ProbeError("invalid hooks.state in config.toml")
  const entries: Record<string, Json> = {}
  for (const [raw, value] of Object.entries(state)) {
    const key = raw.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "")
    const source = /^(.*):[a-z_]+:\d+:\d+$/.exec(key)?.[1]
    if (!source) continue
    if (source !== file) {
      if (resolve(source) === file) throw new ProbeError("ambiguous hooks.json path")
      continue
    }
    if (
      !object(value) ||
      (value.enabled !== undefined && typeof value.enabled !== "boolean") ||
      (value.trusted_hash !== undefined && typeof value.trusted_hash !== "string") ||
      (value.trusted_content_hash !== undefined && typeof value.trusted_content_hash !== "string")
    )
      throw new ProbeError("invalid hooks.state in config.toml")
    const slot = scratch + key.slice(file.length)
    entries[slot] ??= {}
    if (value.enabled !== undefined) entries[slot].enabled = value.enabled
    if (value.trusted_hash !== undefined) entries[slot].trusted_hash = value.trusted_hash
  }
  return stringify({ hooks: { state: entries } })
}

async function list(bin: string, cwd: string, env: NodeJS.ProcessEnv, deadline: number): Promise<Json> {
  const child = spawn(bin, ["app-server"], { env, cwd, detached: true, stdio: ["pipe", "pipe", "ignore"] })
  let closed = false
  const exited = new Promise<void>((done) =>
    child.once("close", () => {
      closed = true
      done()
    }),
  )
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await new Promise<Json>((done, reject) => {
      const fail = (reason: string) => reject(new ProbeError(reason))
      timer = setTimeout(() => fail("timed out after 5 s"), Math.max(0, deadline - Date.now()))
      child.once("error", () => fail("could not start codex"))
      child.once("close", () => fail("Codex exited before replying"))
      child.stdin.on("error", () => fail("Codex closed its input"))
      child.stdout.on("error", () => fail("could not read the Codex reply"))
      let id = 1
      let buffer = ""
      let bytes = 0
      const send = (payload: Json) => child.stdin.write(`${JSON.stringify(payload)}\n`)
      child.stdout.setEncoding("utf8").on("data", (chunk: string) => {
        bytes += Buffer.byteLength(chunk)
        if (bytes > 4 * 1024 * 1024) return fail("Codex reply too large")
        buffer += chunk
        const lines = buffer.split("\n")
        buffer = lines.pop()!
        for (const line of lines) {
          let reply: unknown
          try {
            reply = JSON.parse(line)
          } catch {
            return fail(malformed)
          }
          if (!object(reply)) return fail(malformed)
          if (reply.id === undefined && typeof reply.method === "string") continue
          if (reply.id !== id) return fail(malformed)
          if (reply.error) return fail(id === 1 ? "Codex initialization failed" : "hooks/list failed or is unsupported")
          if (!object(reply.result)) return fail(malformed)
          if (id === 2) return done(reply.result)
          id = 2
          send({ method: "initialized" })
          send({ id, method: "hooks/list", params: { cwds: [cwd] } })
        }
      })
      send({ id, method: "initialize", params: { clientInfo: { name: CLI_NAME, version: "1" } } })
    })
  } finally {
    clearTimeout(timer)
    child.stdin.end()
    // The npm launcher starts the actual server as a second process.
    if (child.pid && !closed) {
      try {
        process.kill(-child.pid, "SIGKILL")
      } catch {
        child.kill("SIGKILL")
      }
    }
    child.stdout.destroy()
    await exited
  }
}

function inventory(reply: Json, cwd: string, scratch: string, file: string, expected: Installed[]): Hook[] {
  const entry: unknown = Array.isArray(reply.data) && reply.data.length === 1 && reply.data[0]
  if (!object(entry) || entry.cwd !== cwd || !Array.isArray(entry.hooks)) throw new ProbeError(malformed)
  for (const messages of [entry.warnings, entry.errors]) {
    if (!Array.isArray(messages)) throw new ProbeError(malformed)
    if (messages.length) throw new ProbeError("Codex reported problems loading hooks")
  }
  const byKey = new Map<string, Json>()
  for (const hook of entry.hooks) {
    if (!object(hook) || typeof hook.key !== "string" || byKey.has(hook.key)) throw new ProbeError(malformed)
    byKey.set(hook.key, hook)
  }
  return expected.map(({ event, suffix, command }) => {
    const hook = byKey.get(scratch + suffix)
    if (hook?.source !== "user" || hook.sourcePath !== scratch || hook.command !== command || hook.eventName !== event[0]!.toLowerCase() + event.slice(1))
      throw new ProbeError("hooks/list did not match hooks.json")
    const status = statuses.find((value) => value === hook.trustStatus)
    if (!status || typeof hook.enabled !== "boolean" || typeof hook.currentHash !== "string" || !hook.currentHash) throw new ProbeError(malformed)
    return { event, key: file + suffix, status: hook.enabled ? status : "disabled", currentHash: hook.currentHash }
  })
}

function stamp(path: string) {
  const stat = statSync(path, { throwIfNoEntry: false })
  return stat && [stat.size, stat.mtimeMs]
}

function cachedHooks(path: string, key: string, file: string, expected: Installed[]): Hook[] | undefined {
  try {
    const saved = JSON.parse(readFileSync(path, "utf8"))
    if (saved.key !== key || !Array.isArray(saved.hooks) || saved.hooks.length !== expected.length) return
    if (
      expected.every(({ event, suffix }, i) => {
        const hook = saved.hooks[i]
        return hook.event === event && hook.key === file + suffix && [...statuses, "disabled"].includes(hook.status)
      })
    )
      return saved.hooks
  } catch {}
}

function saveCache(cache: string, key: string, hooks: Hook[]) {
  const temp = `${cache}.${process.pid}.tmp`
  try {
    privateDir(dirname(cache))
    const summary = hooks.map(({ event, key, status }) => ({ event, key, status }))
    writeFileSync(temp, JSON.stringify({ key, hooks: summary }), { mode: 0o600, flag: "wx" })
    try {
      renameSync(temp, cache)
    } finally {
      rmSync(temp, { force: true })
    }
  } catch {}
}

export async function codexHookTrust({ env, file, bin, prefixes = [], cached }: Options): Promise<Trust> {
  const deadline = Date.now() + 5000
  let disabled = false
  try {
    const hooksStamp = stamp(file)
    if (!hooksStamp) return { hooks: [], disabled }
    const contents = readFileSync(file)
    const expected = installed(contents.toString("utf8"), prefixes)
    if (!expected.length) return { hooks: [], disabled }
    if (!bin || !stamp(bin)) throw new ProbeError("codex not found")
    file = resolve(file)
    if (realpathSync(file) !== file) throw new ProbeError("ambiguous hooks.json path")
    const configPath = join(dirname(file), "config.toml")
    const configStamp = stamp(configPath)
    let config: Json
    try {
      config = configStamp ? parse(readFileSync(configPath, "utf8")) : {}
    } catch {
      throw new ProbeError("could not parse config.toml")
    }
    disabled = object(config.features) && config.features.hooks === false
    const binary = realpathSync(bin)
    const key = JSON.stringify([file, hooksStamp, configStamp, binary, stamp(binary)])
    const path = resolve(relayDir(env), "codex-trust.json")
    const cache = cached && !path.startsWith(`${dirname(file)}/`) ? path : undefined
    if (cache) {
      const hooks = cachedHooks(cache, key, file, expected)
      if (hooks) return { hooks, disabled }
    }
    const root = mkdtempSync(join(tmpdir(), "scp-codex-trust-"))
    let hooks: Hook[]
    try {
      const home = realpathSync(root)
      const cwd = join(home, "work")
      const dirs = {
        CODEX_HOME: join(home, ".codex"),
        XDG_CONFIG_HOME: join(home, ".config"),
        XDG_DATA_HOME: join(home, ".data"),
        XDG_STATE_HOME: join(home, ".state"),
        XDG_CACHE_HOME: join(home, ".cache"),
      }
      for (const dir of [cwd, ...Object.values(dirs)]) mkdirSync(dir, { mode: 0o700 })
      const scratch = join(dirs.CODEX_HOME, "hooks.json")
      writeFileSync(scratch, contents)
      writeFileSync(join(dirs.CODEX_HOME, "config.toml"), scratchConfig(config, file, scratch))
      const reply = await list(binary, cwd, { PATH: env.PATH ?? "", HOME: home, ...dirs }, deadline)
      hooks = inventory(reply, cwd, scratch, file, expected)
    } finally {
      rmSync(root, { recursive: true, force: true, maxRetries: 2 })
    }
    if (cache) saveCache(cache, key, hooks)
    return { hooks, disabled }
  } catch (error) {
    return { reason: error instanceof ProbeError ? error.message : "could not check hooks.json", disabled }
  }
}

export async function codexTrustLines(options: Options, reviewShown = false): Promise<string[]> {
  const result = await codexHookTrust(options)
  const lines: string[] = []
  if (result.disabled) lines.push("! Codex hooks are disabled by features.hooks = false in config.toml.")
  if ("reason" in result) {
    if (!options.cached) lines.push(`Cannot tell whether Codex trusts the ${CLI_NAME} hooks (${result.reason}).`)
    return lines
  }
  const events = (...states: Hook["status"][]) => [...new Set(result.hooks.filter((hook) => states.includes(hook.status)).map((hook) => hook.event))].join(", ")
  const disabled = events("disabled")
  if (disabled) lines.push(`! Codex has disabled the ${CLI_NAME} hooks for ${disabled} in ${options.file}.`)
  const skipped = events("modified", "untrusted")
  if (skipped) {
    lines.push(`! Codex is skipping the ${CLI_NAME} hooks for ${skipped} in ${options.file}: they are not trusted.`)
    if (!reviewShown) lines.push(CODEX_ACTION)
  }
  return lines
}

export async function setupWithTrust(options: SetupOptions, deps: SetupDeps): Promise<number> {
  const following: string[] = []
  let check: Options | undefined
  let reviewShown = false
  const code = relaySetup(options, {
    ...deps,
    out: (line) => (check ? following.push(line) : deps.out(line)),
    checkCodex(bin, target, review) {
      reviewShown = review
      check = { env: deps.env, file: target.file, bin, prefixes: launcherPrefixes(target.launch) }
    },
  })
  if (check) for (const line of await codexTrustLines(check, reviewShown)) deps.out(line)
  for (const line of following) deps.out(line)
  return code
}

export async function installedCodexTrust(env: NodeJS.ProcessEnv, cwd: string, cached: boolean, reviewShown = false): Promise<string[]> {
  const file = hooksTarget("codex", "user", env, cwd)
  if (!existsSync(file)) return []
  const which = (name: string) => whichOnPath(name, env)
  const bin = detectHarnesses(env, which).get("codex")
  if (!bin) return []
  const swarm = which(CLI_NAME)
  const prefixes = swarm ? launcherPrefixes({ launcher: launcher(swarm, env, which).argv }) : []
  return codexTrustLines({ env, file, bin, cached, prefixes }, reviewShown)
}
