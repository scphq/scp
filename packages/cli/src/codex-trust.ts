import { spawn } from "node:child_process"
import { createHash } from "node:crypto"
import { mkdirSync, mkdtempSync, readFileSync, realpathSync, renameSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { basename, dirname, join, relative, resolve, sep } from "node:path"
import { isDeepStrictEqual } from "node:util"
import { privateDir, readOwnedFile, relayDir } from "@scp-dev/broker"
import { CLI_NAME } from "@scp-dev/core"
import { stringify } from "smol-toml"
import { CODEX_ACTION, codexHookConfig } from "./codex-hooks"
import { ours } from "./hooks"
import { hooksTarget } from "./install"
import { launcher } from "./launcher"
import { launcherPrefixes, relaySetup, type SetupDeps, type SetupOptions, whichOnPath } from "./setup"
import { shimArgv } from "./win-shim"

type Json = Record<string, unknown>
type Mode = "write" | "plan" | "warning"
type Options = {
  env: NodeJS.ProcessEnv
  file: string
  bin: string | undefined
  prefixes?: string[]
  now?: Date | undefined
}
type LineOptions = Options & { mode: Mode }
type Installed = { event: string; suffix: string; command: string }
const statuses = ["trusted", "modified", "untrusted", "managed"] as const
type Hook = { event: string; key: string; status: (typeof statuses)[number] | "disabled"; currentHash?: string }
type Trust = { hooks: Hook[]; disabled: boolean; age?: number } | { reason: string; disabled: boolean }

const object = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value)
const malformed = "malformed hooks/list reply"
const mismatch = "hooks/list did not match hooks.json"
const turnedOff = "Codex hooks are turned off in Codex's config (features.hooks = false), so SCP's hooks will not run."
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

function scratchConfig(config: Json, paths: Map<string, string>): string {
  const state = object(config.hooks) ? config.hooks.state : undefined
  if (state === undefined) return ""
  if (!object(state)) throw new ProbeError("invalid hooks.state in config.toml")
  const entries: Record<string, Json> = {}
  for (const [raw, value] of Object.entries(state)) {
    const key = raw.replace(/^\p{White_Space}+|\p{White_Space}+$/gu, "")
    const source = /^(.*):[a-z_]+:\d+:\d+$/.exec(key)?.[1]
    if (!source) continue
    const scratch = paths.get(source)
    if (!scratch) {
      if (paths.has(resolve(source))) throw new ProbeError("ambiguous hooks.json path")
      continue
    }
    if (
      !object(value) ||
      (value.enabled !== undefined && typeof value.enabled !== "boolean") ||
      (value.trusted_hash !== undefined && typeof value.trusted_hash !== "string") ||
      (value.trusted_content_hash !== undefined && typeof value.trusted_content_hash !== "string")
    )
      throw new ProbeError("invalid hooks.state in config.toml")
    const slot = scratch + key.slice(source.length)
    entries[slot] ??= {}
    if (value.enabled !== undefined) entries[slot].enabled = value.enabled
    if (value.trusted_hash !== undefined) entries[slot].trusted_hash = value.trusted_hash
  }
  return stringify({ hooks: { state: entries } })
}

type InventoryReply = { reply: Json; version: string | undefined }

export function stderrLine(tail: Buffer): string {
  const ansi = /(?:\x1b\[|\x9b)[0-?]*[ -/]*[@-~]|(?:\x1b\]|\x9d)[^\x07\x1b\x9c]*(?:\x07|\x1b\\|\x9c)|\x1b[ -/]*[0-~]/g
  for (const raw of tail.toString("utf8").replace(ansi, "").split("\n").reverse()) {
    const line = raw.replace(/[\p{Cc}\p{Cf}\u2028\u2029]/gu, "").trim()
    if (!line) continue
    const chars = [...line]
    return chars.length > 200 ? `${chars.slice(0, 200).join("")}...` : line
  }
  return ""
}

async function list(argv: string[], cwd: string, env: NodeJS.ProcessEnv, deadline: number): Promise<InventoryReply> {
  const child = spawn(argv[0]!, argv.slice(1), { env, cwd, detached: true, stdio: ["pipe", "pipe", "pipe"] })
  const tail = Buffer.alloc(4096)
  child.stderr.on("error", () => {})
  const drainStderr = () => {
    for (let chunk = child.stderr.read(); chunk !== null; chunk = child.stderr.read()) {
      const bytes = chunk.subarray(-tail.length)
      tail.copyWithin(0, bytes.length)
      bytes.copy(tail, tail.length - bytes.length)
    }
  }
  child.stderr.on("readable", drainStderr)
  let closed = false
  const exited = new Promise<void>((done) =>
    child.once("close", () => {
      closed = true
      done()
    }),
  )
  let timer: ReturnType<typeof setTimeout> | undefined
  try {
    return await new Promise<InventoryReply>((done, reject) => {
      const fail = (reason: string) => reject(new ProbeError(reason))
      let id = 1
      let exit: string | undefined
      timer = setTimeout(
        () => {
          if (exit) drainStderr()
          const phase = id === 1 ? "started but did not answer initialize" : "answered initialize but not hooks/list"
          const line = exit && stderrLine(tail)
          fail(`timed out after 5 s; codex app-server ${exit ?? phase}${line ? `: ${line}` : ""}`)
        },
        Math.max(0, deadline - Date.now()),
      )
      child.once("error", () => fail("could not start codex"))
      // A descendant holding only stderr must not delay the end of the probe.
      let stdoutClosed = false
      child.once("exit", (code, signal) => {
        exit = signal ? `exited on signal ${signal}` : `exited with code ${code}`
        if (stdoutClosed) fail("Codex exited before replying")
      })
      child.stdout.once("close", () => {
        stdoutClosed = true
        if (exit) fail("Codex exited before replying")
      })
      child.stdin.on("error", () => fail("Codex closed its input"))
      child.stdout.on("error", () => fail("could not read the Codex reply"))
      let version: string | undefined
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
          if (id === 2) return done({ reply: reply.result, version })
          if (typeof reply.result.userAgent === "string") version = /^[^/ ]+\/([^ ]+)/.exec(reply.result.userAgent)?.[1]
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
    child.stderr.destroy()
    await exited
  }
}

function inventory(reply: Json, cwd: string, paths: Map<string, string>, file: string, expected: Installed[]): Hook[] {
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
  const sources = [...paths.values()]
  let selected: string | undefined
  return expected.map(({ event, suffix, command }) => {
    const [scratch, other] = sources.filter((path) => byKey.has(path + suffix))
    if (!scratch || other || (selected && selected !== scratch)) throw new ProbeError(mismatch)
    selected = scratch
    const hook = byKey.get(scratch + suffix)
    if (hook?.source !== "user" || hook.sourcePath !== scratch || hook.command !== command || hook.eventName !== event[0]!.toLowerCase() + event.slice(1))
      throw new ProbeError(mismatch)
    const status = statuses.find((value) => value === hook.trustStatus)
    if (!status || typeof hook.enabled !== "boolean" || typeof hook.currentHash !== "string" || !hook.currentHash) throw new ProbeError(malformed)
    return { event, key: file + suffix, status: hook.enabled ? status : "disabled", currentHash: hook.currentHash }
  })
}

const sha256 = (data: Buffer | string) => createHash("sha256").update(data).digest("hex")
const release = /^[0-9]+\.[0-9]+\.[0-9]+(?:[-+][0-9A-Za-z.+-]+)?$/

function binaryStamp(binary: string) {
  const { size, mtimeNs, ino, ctimeNs } = statSync(binary, { bigint: true })
  let packageHash: string | null = null
  try {
    packageHash = sha256(readFileSync(join(dirname(dirname(binary)), "package.json")))
  } catch (error) {
    if ((error as NodeJS.ErrnoException).code !== "ENOENT") throw error
  }
  return { size, mtimeNs, ino, ctimeNs, packageHash }
}

function cacheStamp(bin: string, binary: string) {
  if (!["codex", "codex.js"].includes(basename(binary))) return
  if (bin.split(sep).includes("shims") || binary.split(sep).includes("shims")) return
  try {
    return binaryStamp(binary)
  } catch {
    return undefined
  }
}

export function codexTrustKey(
  file: string,
  contents: Buffer,
  config: Buffer | undefined,
  binary: string,
  stamp: ReturnType<typeof binaryStamp>,
  version: string,
  linked?: { real: string; explicit: boolean },
) {
  const { size, mtimeNs, ino, ctimeNs, packageHash } = stamp
  return sha256(
    JSON.stringify([
      file,
      sha256(contents),
      config && sha256(config),
      binary,
      String(size),
      String(mtimeNs),
      String(ino),
      String(ctimeNs),
      packageHash,
      version,
      ...(linked ? [linked.real, linked.explicit] : []),
    ]),
  )
}

function outsideCodexHome(dir: string, home: string) {
  // The cache directory may not exist until the first successful probe.
  while (true) {
    try {
      const path = relative(home, realpathSync(dir))
      return path === ".." || path.startsWith("../")
    } catch (error) {
      if ((error as NodeJS.ErrnoException).code !== "ENOENT" || dirname(dir) === dir) return false
      dir = dirname(dir)
    }
  }
}

function readCache(path: string, now: number) {
  // JSON.parse otherwise loses the distinction between 1 and 1.0.
  const saved: unknown = JSON.parse(readOwnedFile(path), (key, value, context?: { source?: string }) =>
    key === "checkedAt" && context?.source !== String(value) ? undefined : value,
  )
  if (
    !object(saved) ||
    typeof saved.key !== "string" ||
    !Array.isArray(saved.hooks) ||
    typeof saved.version !== "string" ||
    !release.test(saved.version) ||
    typeof saved.disabled !== "boolean" ||
    typeof saved.checkedAt !== "number" ||
    !Number.isSafeInteger(saved.checkedAt) ||
    saved.checkedAt < 0 ||
    saved.checkedAt > now
  )
    throw new ProbeError("invalid cache")
  return { saved, version: saved.version, disabled: saved.disabled, age: Math.floor((now - saved.checkedAt) / 60) }
}

function cachedHooks(saved: Json, file: string, expected: Installed[]): Hook[] | undefined {
  const hooks = saved.hooks
  if (!Array.isArray(hooks) || hooks.length !== expected.length) return
  if (
    expected.every(({ event, suffix }, i) => {
      const hook = hooks[i]
      return hook?.event === event && hook.key === file + suffix && [...statuses, "disabled"].includes(hook.status)
    })
  )
    return hooks
}

function saveCache(cache: string, key: string, version: string, checkedAt: number, disabled: boolean, hooks: Hook[]) {
  const temp = `${cache}.${process.pid}.tmp`
  try {
    privateDir(dirname(cache))
    const summary = hooks.map(({ event, key, status }) => ({ event, key, status }))
    writeFileSync(temp, JSON.stringify({ key, version, checkedAt, disabled, hooks: summary }), { mode: 0o600, flag: "wx" })
    try {
      renameSync(temp, cache)
    } finally {
      rmSync(temp, { force: true })
    }
  } catch {}
}

export async function codexHookTrust({ env, file, bin, prefixes = [], cached, now }: Options & { cached?: boolean }): Promise<Trust> {
  const deadline = Date.now() + 5000
  const seconds = () => Math.floor((now?.getTime() ?? Date.now()) / 1000)
  const { bytes, config, disabled } = codexHookConfig(file)
  if (disabled) return { hooks: [], disabled }
  try {
    if (!statSync(file, { throwIfNoEntry: false })) return { hooks: [], disabled }
    const contents = readFileSync(file)
    const expected = installed(contents.toString("utf8"), prefixes)
    if (!expected.length) return { hooks: [], disabled }
    file = resolve(file)
    const dir = dirname(file)
    const codexHome = realpathSync(dir)
    const linked = codexHome !== dir ? { real: codexHome, explicit: !!env.CODEX_HOME } : undefined
    if (!bin) throw new ProbeError("codex not found")
    let binary: string
    try {
      binary = realpathSync(bin)
    } catch {
      throw new ProbeError("codex not found")
    }
    const stamp = cacheStamp(bin, binary)
    const path = resolve(relayDir(env), "codex-trust.json")
    if (cached && (!stamp || !outsideCodexHome(dirname(path), codexHome))) throw new ProbeError("invalid cache")
    const entry = cached ? readCache(path, seconds()) : undefined
    if (!config && !bytes) throw new ProbeError("could not parse config.toml")
    const key = (version: string) => stamp && codexTrustKey(file, contents, bytes, binary, stamp, version, linked)
    if (entry) {
      const { saved, version, disabled, age } = entry
      const hooks = cachedHooks(saved, file, expected)
      if (!hooks || saved.key !== key(version)) throw new ProbeError("invalid cache")
      return { hooks, disabled, age }
    }
    if (!config) throw new ProbeError("could not parse config.toml")
    const root = mkdtempSync(join(tmpdir(), "scp-codex-trust-"))
    let hooks: Hook[]
    let version: string | undefined
    try {
      const base = realpathSync(root)
      const cwd = join(base, "work")
      const home = linked ? join(base, "link") : base
      const real = linked ? join(base, "home") : base
      if (linked) {
        mkdirSync(real, { mode: 0o700 })
        symlinkSync(real, home)
      }
      const scratch = join(real, ".codex")
      const dirs = {
        XDG_CONFIG_HOME: join(base, ".config"),
        XDG_DATA_HOME: join(base, ".data"),
        XDG_STATE_HOME: join(base, ".state"),
        XDG_CACHE_HOME: join(base, ".cache"),
      }
      for (const dir of [cwd, scratch, ...Object.values(dirs)]) mkdirSync(dir, { mode: 0o700 })
      const probe: NodeJS.ProcessEnv = { PATH: env.PATH ?? "", HOME: home, ...dirs }
      if (!linked || linked.explicit) probe.CODEX_HOME = join(home, ".codex")
      // Codex may resolve an explicit home before looking up trust.
      const paths = new Map([[file, join(home, ".codex", "hooks.json")]])
      const copy = join(scratch, "hooks.json")
      if (linked) paths.set(join(codexHome, "hooks.json"), copy)
      writeFileSync(copy, contents)
      writeFileSync(join(scratch, "config.toml"), scratchConfig(config, paths))
      const command = shimArgv([binary, "app-server"], env)
      if ("problem" in command) throw new ProbeError(command.problem)
      const result = await list(command.argv, cwd, probe, deadline)
      version = result.version
      hooks = inventory(result.reply, cwd, paths, file, expected)
    } finally {
      rmSync(root, { recursive: true, force: true, maxRetries: 2 })
    }
    if (version && release.test(version)) {
      const digest = key(version)
      if (digest && outsideCodexHome(dirname(path), codexHome) && isDeepStrictEqual(cacheStamp(bin, binary), stamp))
        saveCache(path, digest, version, seconds(), disabled, hooks)
    }
    return { hooks, disabled }
  } catch (error) {
    return { reason: error instanceof ProbeError ? error.message : "could not check hooks.json", disabled }
  }
}

export async function codexTrustLines(options: LineOptions, reviewShown = false): Promise<string[]> {
  const result = await codexHookTrust({ ...options, cached: options.mode !== "write" })
  return trustLines(options, result, reviewShown)
}

function trusted(hooks: Hook[]) {
  return hooks.length > 0 && hooks.every(({ status }) => status === "trusted" || status === "managed")
}

function trustLines(options: LineOptions, result: Trust, reviewShown: boolean): string[] {
  if (result.disabled) return options.mode === "write" ? [turnedOff] : []
  const lines: string[] = []
  const warning = options.mode === "warning"
  if (warning && "reason" in result) return []
  if (options.mode === "plan") {
    if ("reason" in result)
      return [
        `Codex hook trust not checked. \`${CLI_NAME} hooks install --harness codex --scope user --write\` installs or updates SCP's Codex hooks, then checks trust.`,
      ]
    if (!result.hooks.length) return ["SCP's Codex hooks are not installed."]
    const age = result.age ? `${result.age} min` : "less than a minute"
    lines.push(`Codex hook trust (cached ${age} ago).${trusted(result.hooks) ? ` All ${CLI_NAME} hooks are trusted or managed.` : ""}`)
  }
  if ("reason" in result) {
    lines.push(`Cannot tell whether Codex trusts the ${CLI_NAME} hooks (${result.reason}).`)
    return lines
  }
  const events = (...states: Hook["status"][]) => [...new Set(result.hooks.filter((hook) => states.includes(hook.status)).map((hook) => hook.event))].join(", ")
  const disabled = events("disabled")
  if (!warning && disabled) lines.push(`! Codex has disabled the ${CLI_NAME} hooks for ${disabled} in ${options.file}.`)
  const skipped = events("modified", "untrusted")
  if (skipped) {
    lines.push(`! Codex is skipping the ${CLI_NAME} hooks for ${skipped} in ${options.file}: they are not trusted.`)
    if (!warning && !reviewShown) lines.push(CODEX_ACTION)
  }
  return lines
}

export async function setupWithTrust(options: SetupOptions, deps: SetupDeps): Promise<number> {
  const following: string[] = []
  let check: LineOptions | undefined
  let reviewShown = false
  const code = relaySetup(options, {
    ...deps,
    out: (line) => (check ? following.push(line) : deps.out(line)),
    checkCodex(bin, target, review) {
      reviewShown = review
      check = {
        env: deps.env,
        file: target.file,
        bin,
        prefixes: launcherPrefixes(target.launch),
        mode: options.fromUp ? "warning" : options.write ? "write" : "plan",
        now: deps.now,
      }
    },
  })
  if (check) for (const line of await codexTrustLines(check, reviewShown)) deps.out(line)
  for (const line of following) deps.out(line)
  return code
}

function installedOptions(env: NodeJS.ProcessEnv, cwd: string): Options {
  const file = hooksTarget("codex", "user", env, cwd)
  const which = (name: string) => whichOnPath(name, env)
  const bin = which("codex")
  const swarm = bin && which(CLI_NAME)
  const prefixes = swarm ? launcherPrefixes({ launcher: launcher(swarm, env, which).argv }) : []
  return { env, file, bin, prefixes }
}

export async function installedCodexTrust(env: NodeJS.ProcessEnv, cwd: string, mode: Mode, reviewShown = false, now?: Date): Promise<string[]> {
  const options = installedOptions(env, cwd)
  if (!options.bin) return mode === "write" && codexHookConfig(options.file).disabled ? [turnedOff] : []
  return codexTrustLines({ ...options, mode, now }, reviewShown)
}

export async function codexHookStatus(env: NodeJS.ProcessEnv, cwd: string) {
  const options = installedOptions(env, cwd)
  const result = options.bin ? await codexHookTrust({ ...options, cached: true }) : { hooks: [], disabled: codexHookConfig(options.file).disabled }
  const warnings = trustLines({ ...options, mode: "warning" }, result, false)
  let advice = CODEX_ACTION
  if (result.disabled) advice = turnedOff
  else if ("hooks" in result && trusted(result.hooks)) advice = `Run \`${CLI_NAME} setup\` to check that ${CLI_NAME}'s hooks are installed for codex.`
  return { warnings, advice }
}
