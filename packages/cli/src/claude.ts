import { spawn } from "node:child_process"
import { randomBytes } from "node:crypto"
import { existsSync, lstatSync, readdirSync, readFileSync, symlinkSync, unlinkSync, writeFileSync } from "node:fs"
import { basename, join } from "node:path"
import { privateDir, relayDir } from "@scp-dev/broker"
import { CLI_NAME, validHandle } from "@scp-dev/core"
import { type AttributeDeps, attribute, attributed, validateUnder, underText, type Attribution } from "./attribute"
import { CHANNELS_ENV, CLAUDE_SESSION_ENV, RelayUsage } from "./common"
import { deriveHandle } from "./identity"
import { goneCommand, mcpMount, mcpWords, mountVars, pinMode } from "./native"
import { joinMode } from "./relay"
import { entryArgv, mcpFile, mountedEntry, whichOnPath } from "./setup"
import { SELF } from "./term"
import { safeCwd } from "./cwd"
import type { ClaudeBgDeps } from "./claude-bg"
import { spawnObjective } from "./obj-fleet"
import { shimArgv } from "./win-shim"

export const CHANNEL_FLAGS = ["--dangerously-load-development-channels", "server:scp"]

type Env = Record<string, string | undefined>

/** `swarm claude [--bg] [--name N | --as N] [--root] [--under ADDR] [--] [claude args...]`: the handle, whether it runs in the background or as a root, and the arguments passed through to claude */
export function claudeArgv(argv: string[]): { name?: string; bg?: true; root?: true; under?: string; args: string[] } {
  let name: string | undefined
  let bg = false
  let under: string | undefined
  let root = false
  let i = 0
  for (;;) {
    const arg = argv[i]
    if (arg === "--bg" || arg === "--background") {
      bg = true
      i++
    } else if (arg === "--under" || arg?.startsWith("--under=")) {
      under = arg === "--under" ? argv[++i] : arg.slice(8)
      if (under === undefined) throw new RelayUsage("--under takes an address")
      i++
    } else if (arg === "--root") {
      root = true
      i++
    } else if (arg === "--name" || arg === "--as") {
      if (argv[i + 1] === undefined) throw new RelayUsage(`${CLI_NAME} claude ${arg} takes a handle`)
      name = argv[i + 1]
      i += 2
    } else if (arg?.startsWith("--name=") || arg?.startsWith("--as=")) {
      name = arg.slice(arg.indexOf("=") + 1)
      i++
    } else break
  }
  if (argv[i] === "--") i++
  validateUnder(under, root)
  name = name?.replace(/^(?:local|me)\//, "")
  if (name !== undefined && !validHandle(name)) throw new RelayUsage(`--name ${JSON.stringify(name)} is not a valid agent handle`)
  const args = argv.slice(i)
  if (!bg) bg = optionsOf(args).some((arg) => arg === "--bg" || arg === "--background")
  return {
    ...(under !== undefined ? { under } : {}),
    ...(name !== undefined ? { name } : {}),
    ...(bg ? { bg: true as const } : {}),
    ...(root ? { root: true as const } : {}),
    args,
  }
}

/** claude's options: its arguments before any `--` */
const optionsOf = (args: string[]): string[] => (args.includes("--") ? args.slice(0, args.indexOf("--")) : args)

/** `added` placed before any `--`, after the user's own arguments so a variadic option of ours never takes their prompt */
function beforeDashes(args: string[], added: string[]): string[] {
  const at = optionsOf(args).length
  return [...args.slice(0, at), ...added, ...args.slice(at)]
}

/** claude's arguments with the scp channel and what SCP adds placed before any `--` */
export function claudeLaunchArgs(args: string[], added: string[]): string[] {
  const channels = optionsOf(args).some((arg) => arg === "server:scp" || arg === `${CHANNEL_FLAGS[0]}=server:scp`) ? [] : CHANNEL_FLAGS
  return beforeDashes(args, [...channels, ...added])
}

/** a launcher's own identity, which claude's daemon must not keep for the sessions it starts later */
export const LAUNCHER_IDENTITY = [
  ...CLAUDE_SESSION_ENV,
  "SCP_NAME",
  "SCP_GRANT",
  "SCP_SESSION",
  "SCP_PARENT",
  "SCP_UNDER",
  "SCP_HARNESS",
  "SCP_SHIM_BINDING",
  "SCP_SPAWN_RUNNER",
  "SCP_HARNESS_ORIGIN",
  CHANNELS_ENV,
  "SCP_ROOT",
]
/** where the shim finds the broker and its labels, passed on since a background session's environment is the daemon's */
const SHIM_VARS = ["SCP_LABELS", "SCP_DIR", "XDG_STATE_HOME"]

/** the words of Claude Code's `swarm mcp` mount */
export const CLAUDE_MCP = ["--harness", "claude", "--channels"]

/** the MCP configs `swarm claude --bg` writes, and `<short id>.json` links to the one each session runs with */
export const bgDir = (env: Env): string => join(relayDir(env as NodeJS.ProcessEnv), "claude-bg")

/**
 * the scp server of a background session: the user's mount with `--channels`, else this CLI's, with the name, parent request and grant in its env, and
 * the session a resume continues as `SCP_HARNESS_ORIGIN`. With a native swarm it runs the native `swarm mcp` directly, with the user's mount's words
 * when it has `--channels`, as it does through Node when the mount's command is gone. It has the mount's name, so it replaces the mount for that
 * session; the grant is set even when empty, so one in the daemon's environment never applies
 */
export function bgMount(env: Env, name: string | undefined, origin?: string): Record<string, unknown> {
  let entry: Record<string, unknown> | undefined
  try {
    entry = mountedEntry("claude", mcpFile("claude", env))
  } catch {}
  const mounted = entry ? entryArgv("claude", entry) : []
  const channels = mounted.includes("--channels")
  const fresh = mcpMount(SELF, channels ? mcpWords(mounted, CLAUDE_MCP) : CLAUDE_MCP, env)
  const repaired = channels && goneCommand(mounted[0])
  const argv = fresh.native || !channels || repaired ? fresh.argv : mounted
  // the root mark is the launch's own, never one saved in the configured mount
  const base = Object.fromEntries(
    Object.entries(entry?.env && typeof entry.env === "object" ? (entry.env as Record<string, string>) : {}).filter(([key]) => key !== "SCP_ROOT"),
  )
  const vars = Object.fromEntries(SHIM_VARS.flatMap((key) => (env[key] ? [[key, env[key]]] : [])))
  return {
    type: "stdio",
    command: argv[0],
    args: argv.slice(1),
    env: {
      ...(fresh.native || repaired ? mountVars(base, fresh) : pinMode(base, env)),
      ...vars,
      ...(name !== undefined ? { SCP_NAME: name } : {}),
      SCP_UNDER: env.SCP_UNDER ?? "",
      SCP_GRANT: env.SCP_GRANT ?? "",
      // a grant that places a root (an operator's start grant) keeps the session as protected from cleanup as --root does
      ...(env.SCP_ROOT === "1" && env.SCP_GRANT ? { SCP_ROOT: "1" } : {}),
      ...(origin !== undefined ? { SCP_HARNESS_ORIGIN: origin } : {}),
    },
  }
}

const STRICT_HINT = `${CLI_NAME} claude: --strict-mcp-config without --mcp-config drops the scp mount, so messages cannot wake this session`

/** whether claude will mount an MCP server named scp from somewhere this launcher cannot see: a config passed on the command line */
function externalMcp(args: string[]): boolean {
  return args.some((arg) => arg === "--mcp-config" || arg.startsWith("--mcp-config="))
}

/** without --name, the line that asks the session to name itself, unless it does not join at start or the arguments set a system prompt */
export function namePrompt(name: string | undefined, args: string[], env: Env, cwd: string): string[] {
  if (name !== undefined || joinMode(env) === "manual" || args.some((arg) => /^--(append-)?system-prompt/.test(arg))) return []
  const handle = env.SCP_NAME || deriveHandle("claude-code", cwd)
  return [
    "--append-system-prompt",
    `You are on the SCP network as ${handle}. Pick a short descriptive name for yourself with \`${CLI_NAME} name <name>\` when you know what you're working on.`,
  ]
}

/** why Claude Code's scp mount cannot wake this session, with the fix, else undefined; user, local and project scopes count */
export function mountHint(env: Env, cwd: string = safeCwd()): string | undefined {
  const file = mcpFile("claude", env)
  const entries: Record<string, unknown>[] = []
  try {
    const user = mountedEntry("claude", file)
    if (user) entries.push(user)
    const config = existsSync(file) ? (JSON.parse(readFileSync(file, "utf8")) as { projects?: Record<string, { mcpServers?: Record<string, unknown> }> }) : {}
    const local = config.projects?.[cwd]?.mcpServers?.scp
    if (local && typeof local === "object") entries.push(local as Record<string, unknown>)
  } catch {
    return `${CLI_NAME} claude: ${file} is unreadable, so the scp mount is unchecked; fix it or run ${CLI_NAME} setup --write`
  }
  const project = join(cwd, ".mcp.json")
  try {
    const entry = existsSync(project) ? mountedEntry("claude", project) : undefined
    if (entry) entries.push(entry)
  } catch {}
  if (!entries.length) return `${CLI_NAME} claude: Claude Code has no scp MCP mount, so messages cannot wake this session; run ${CLI_NAME} setup --write`
  const channels = entries.filter((entry) => entryArgv("claude", entry).includes("--channels"))
  if (!channels.length) return `${CLI_NAME} claude: the scp mount lacks --channels, so messages cannot wake this session; run ${CLI_NAME} setup --write`
  if (channels.every((entry) => goneCommand(entry.command)))
    return `${CLI_NAME} claude: the scp mount runs ${String(channels[0]!.command)}, which is gone (moved by an upgrade?); run ${CLI_NAME} setup --write`
  return undefined
}

type Agent = { id: string; sessionId?: string; name?: string; pid?: number; state?: string }

export type ClaudeDeps = {
  out?: (line: string) => void
  /** renames a local agent endpoint, as `swarm name --endpoint <from> <to>`; resolves with the exit code */
  rename?: (from: string, to: string) => Promise<number>
  attribute?: AttributeDeps
  bg?: ClaudeBgDeps
}

const SHORT_ID = /^[0-9a-f]{8}$/
/** the short id `claude --bg` prints for the session it backgrounded */
export const BACKGROUNDED = /backgrounded\s*\S\s*([0-9a-f]{8})/

/**
 * `claude agents <args>` without blocking the process, stdin closed and stderr dropped, ended after 15 s or once it printed 1 MiB: what it printed,
 * and whether it exited successfully
 */
function agentsListing(bin: string, args: string[], env: Env): Promise<{ ok: boolean; out: string }> {
  const command = shimArgv([bin, "agents", ...args], env)
  if ("problem" in command) throw new RelayUsage(command.problem)
  return new Promise((done) => {
    const child = spawn(command.argv[0]!, command.argv.slice(1), { env, stdio: ["ignore", "pipe", "ignore"] })
    let out = ""
    const timer = setTimeout(() => child.kill("SIGTERM"), 15_000)
    child.stdout.setEncoding("utf8").on("data", (chunk: string) => {
      out += chunk
      if (out.length > 1 << 20) child.kill("SIGTERM")
    })
    const end = (ok: boolean) => {
      clearTimeout(timer)
      done({ ok, out })
    }
    child.once("error", () => end(false))
    child.once("close", (code) => end(code === 0))
  })
}

/** claude's live background sessions, from `claude agents --json` */
async function liveAgents(bin: string, env: Env): Promise<Agent[]> {
  const run = await agentsListing(bin, ["--json"], env)
  try {
    const listed = JSON.parse(run.out) as unknown
    return Array.isArray(listed) ? (listed as Agent[]).filter((agent) => typeof agent?.id === "string" && agent.state !== "failed") : []
  } catch {
    return []
  }
}

type Mount = Record<"SCP_NAME" | "SCP_GRANT" | "SCP_UNDER" | "SCP_ROOT", string>

/**
 * the name, grant, parent request and root mark the scp mount of the background session `--resume` names ran with, from `<short id>.json`: a resumed
 * session, or a fork of it under a new id, claims them again rather than the caller's. Anything longer than a short id names a session only by its full
 * id, given or as a `<id>.jsonl` transcript path, and Claude Code's listing gives its short id, never its first characters; with no record at all there
 * is nothing to protect and no listing is read. Throws when the listing leaves out a full id whose first characters name a recorded mount, which may
 * be that session's
 */
async function priorMount(args: string[], env: Env, bin: string): Promise<Mount | undefined> {
  const target = resumeTarget(args) ?? ""
  const session = resumedSession(args)
  if (SHORT_ID.test(target)) return recordedMount(env, target)
  if (session === undefined || !anyRecord(env)) return undefined
  const short = await listedShort(bin, env, session)
  if (short) return recordedMount(env, short)
  const prefix = session.slice(0, 8)
  if (!recordedMount(env, prefix)) return undefined
  throw new Error(
    `${CLI_NAME} claude: cannot tell which background session --resume names (claude agents --json --all does not list ${session}, and a background session recorded here as ${prefix} may be it), so it is not resumed under this shell's name and grant`,
  )
}

/**
 * the scp mount variables recorded for the background session `short`: none when no record exists; throws when one exists but cannot be read, as while
 * a rename rewrites it
 */
function recordedMount(env: Env, short: string): Mount | undefined {
  const unreadable = () =>
    new Error(
      `${CLI_NAME} claude: cannot tell which background session --resume names (the background session record ${short}.json cannot be read), so it is not resumed under this shell's name and grant`,
    )
  const file = join(bgDir(env), `${short}.json`)
  let text: string
  try {
    text = readFileSync(file, "utf8")
  } catch (error) {
    // a link whose target is gone is a record that cannot be read, not an absent one
    if ((error as NodeJS.ErrnoException).code === "ENOENT" && !lstatSync(file, { throwIfNoEntry: false })) return undefined
    throw unreadable()
  }
  let vars: unknown
  try {
    vars = JSON.parse(text)?.mcpServers?.scp?.env
  } catch {
    vars = undefined
  }
  if (!vars || typeof vars !== "object") throw unreadable()
  const record = vars as Record<string, unknown>
  const of = (key: string) => (typeof record[key] === "string" ? (record[key] as string) : "")
  return { SCP_NAME: of("SCP_NAME"), SCP_GRANT: of("SCP_GRANT"), SCP_UNDER: of("SCP_UNDER"), SCP_ROOT: of("SCP_ROOT") }
}

/** whether a `<short id>.json` record exists, or may: a directory that cannot be listed counts */
function anyRecord(env: Env): boolean {
  try {
    return readdirSync(bgDir(env)).some((name) => name.endsWith(".json") && SHORT_ID.test(name.slice(0, -".json".length)))
  } catch (error) {
    return (error as NodeJS.ErrnoException).code !== "ENOENT"
  }
}

/** whether claude's options resume or continue a stored session */
export const resumes = (args: string[]): boolean =>
  optionsOf(args).some((arg) => ["-c", "--continue", "-r", "--resume", "--from-pr"].includes(arg) || arg.startsWith("--resume="))

/** the session `--resume`/`-r` names among claude's options, an id in lower case */
export function resumeTarget(args: string[]): string | undefined {
  const options = optionsOf(args)
  for (const [i, arg] of options.entries()) {
    if (arg.startsWith("--resume=")) return idCase(arg.slice("--resume=".length))
    if ((arg === "--resume" || arg === "-r") && options[i + 1] && !options[i + 1]!.startsWith("-")) return idCase(options[i + 1]!)
  }
  return undefined
}

const SESSION_ID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i

/** a short id or a session id typed in any case, in the lower case Claude Code lists it in; anything else as given */
const idCase = (text: string): string => (SHORT_ID.test(text.toLowerCase()) || SESSION_ID.test(text) ? text.toLowerCase() : text)

/** claude's arguments with the id `--resume` or `-r` names in lower case, so the session's claims carry the origin its mount records */
function resumeCase(args: string[]): string[] {
  const options = optionsOf(args).length
  return args.map((arg, i) =>
    i >= options
      ? arg
      : arg.startsWith("--resume=")
        ? `--resume=${idCase(arg.slice("--resume=".length))}`
        : args[i - 1] === "--resume" || args[i - 1] === "-r"
          ? idCase(arg)
          : arg,
  )
}

/**
 * the session id `--resume` names, by id or `<id>.jsonl` transcript path: Claude Code may resume a background session under a new id, whose claims
 * then carry it as their origin; in lower case, as the broker matches it
 */
export function resumedSession(args: string[]): string | undefined {
  const id = resumeName(args)
  return id !== undefined && SESSION_ID.test(id) ? id.toLowerCase() : undefined
}

/** what `--resume` names, a `<id>.jsonl` transcript path read as its id */
function resumeName(args: string[]): string | undefined {
  const target = resumeTarget(args)
  return target?.endsWith(".jsonl") ? basename(target.slice(0, -".jsonl".length)) : target
}

/**
 * the short id Claude Code lists the background session `session` under, from `claude agents --json --all` run without the launcher's identity, so that
 * the caller's grant and root mark never reach it; throws when that listing did not exit successfully or printed no JSON list
 */
async function listedShort(bin: string, env: Env, session: string): Promise<string | undefined> {
  const clean = Object.fromEntries(Object.entries(env).filter(([key]) => !LAUNCHER_IDENTITY.includes(key)))
  const run = await agentsListing(bin, ["--json", "--all"], clean)
  let listed: unknown
  try {
    listed = run.ok ? (JSON.parse(run.out) as unknown) : undefined
  } catch {
    listed = undefined
  }
  if (!Array.isArray(listed)) {
    throw new Error(
      `${CLI_NAME} claude: cannot tell which background session --resume names (claude agents --json --all failed or printed no JSON list), so it is not resumed under this shell's name and grant`,
    )
  }
  const agent = (listed as Agent[]).find((agent) => agent?.sessionId === session)
  return typeof agent?.id === "string" && SHORT_ID.test(agent.id) ? agent.id : undefined
}

/** runs claude with the terminal passed through; resolves with its exit code */
async function runClaude(bin: string, args: string[], env: Env, cwd: string): Promise<number> {
  return (await runClaudeExit(bin, args, env, cwd)).code
}

/** how claude ended: its exit code, and the signal that killed it */
type Exit = { code: number; signal: NodeJS.Signals | null }

async function runClaudeExit(
  bin: string,
  args: string[],
  env: Env,
  cwd: string,
  stdout: "inherit" | "pipe" = "inherit",
  onOut?: (text: string) => void,
): Promise<Exit> {
  const command = shimArgv([bin, ...args], env)
  if ("problem" in command) throw new RelayUsage(command.problem)
  const child = spawn(command.argv[0]!, command.argv.slice(1), { cwd, stdio: ["inherit", stdout, "inherit"], env })
  child.stdout?.on("data", (chunk: Buffer) => {
    process.stdout.write(chunk)
    onOut?.(chunk.toString("utf8"))
  })
  const forward = (signal: NodeJS.Signals) => () => void child.kill(signal)
  const handlers = (["SIGTERM", "SIGHUP"] as const).map((signal) => [signal, forward(signal)] as const)
  const ignore = () => {}
  process.on("SIGINT", ignore)
  for (const [signal, handler] of handlers) process.on(signal, handler)
  try {
    return await new Promise<Exit>((resolve, reject) => {
      child.once("error", reject)
      child.once("close", (code, signal) => resolve({ code: code ?? (signal ? 128 + (signalNumber(signal) ?? 1) : 1), signal: code === null ? signal : null }))
    })
  } finally {
    process.off("SIGINT", ignore)
    for (const [signal, handler] of handlers) process.off(signal, handler)
  }
}

/** `swarm claude --bg`: claude in the background with an scp mount that claims the name and the caller's grant, since the session's env is the daemon's */
async function backgroundCommand(
  name: string | undefined,
  args: string[],
  env: Env,
  cwd: string,
  bin: string,
  out: (line: string) => void,
  err: (line: string) => void,
  attribution?: Attribution,
): Promise<number> {
  const handle = name ?? (env.SCP_NAME || undefined)
  const bg = await import("./claude-bg")
  const free = bg.memoryFreePct(env)
  if (free !== undefined && free < bg.CRITICAL_MEMORY_PCT)
    err(`${CLI_NAME} claude: free memory is at ${free}%, so the background session may be killed as it starts`)
  const dir = privateDir(bgDir(env))
  const file = join(dir, `${randomBytes(8).toString("hex")}.json`)
  writeFileSync(file, `${JSON.stringify({ mcpServers: { scp: bgMount(env, handle, resumedSession(args)) } }, null, 2)}\n`, { mode: 0o600 })
  const options = optionsOf(args)
  const added = [
    ...(options.includes("--bg") || options.includes("--background") ? [] : ["--bg"]),
    ...(handle !== undefined && !options.some((arg) => arg === "-n" || arg === "--name" || arg.startsWith("--name=")) ? ["--name", handle] : []),
    ...namePrompt(handle, args, env, cwd),
    "--mcp-config",
    file,
  ]
  const clean = Object.fromEntries(Object.entries(env).filter(([key]) => !LAUNCHER_IDENTITY.includes(key)))
  let printed = ""
  const { code, signal } = await runClaudeExit(bin, beforeDashes(args, added), clean, cwd, "pipe", (text) => {
    printed += text
  })
  const id = BACKGROUNDED.exec(printed)?.[1]
  const ended = signal ? `was killed by ${signal}` : code !== 0 ? `exited with code ${code}` : undefined
  if (!id) {
    unlinkSync(file)
    err(
      ended
        ? `${CLI_NAME} claude: claude --bg ${ended} before it started a background session${bg.memoryHint(env)}`
        : `${CLI_NAME} claude: claude --bg exited without starting a background session`,
    )
    return code || 1
  }
  try {
    unlinkSync(join(dir, `${id}.json`))
  } catch {}
  symlinkSync(basename(file), join(dir, `${id}.json`))
  const claimed = handle ?? deriveHandle("claude-code", cwd)
  const started = await bg.startOutcome(id, claimed, env)
  if ("died" in started) {
    err(`${CLI_NAME} claude: background session ${id} died as it started: ${started.died}${ended ? `; claude --bg ${ended}` : ""}${bg.memoryHint(env)}`)
    return 1
  }
  const shown = started.endpoint
  const held = shown !== undefined && shown.connections > 0
  if (held && handle !== undefined && shown.handle !== handle) {
    err(`${CLI_NAME} claude: background session ${id} is ${shown.address} on SCP, not local/${handle}: its claim of local/${handle} was refused`)
    return 1
  }
  if (!held && started.asked) {
    out(
      `${CLI_NAME} claude: background session ${id} is not on SCP yet: it claims local/${claimed}${underText(attribution)} once its scp server connects${shown ? `, and its hooks show it as ${shown.address}` : ""}. ${CLI_NAME} claude attach ${id} opens it`,
    )
    return code
  }
  const address = held ? shown.address : `local/${claimed}`
  const under = held ? (shown.parent ? ` under ${shown.parent}` : "") : underText(attribution)
  out(`${CLI_NAME} claude: background session ${id} is ${address} on SCP${under}; messages wake it through its inbox. ${CLI_NAME} claude attach ${id} opens it`)
  return code
}

/** `swarm claude attach <id|name> [--name N]`: `claude attach`, renaming the session's endpoint first */
async function attachCommand(argv: string[], env: Env, err: (line: string) => void, cwd: string, bin: string, deps: ClaudeDeps): Promise<number> {
  let target: string | undefined
  let rename: string | undefined
  for (let i = 0; i < argv.length; i++) {
    const arg = argv[i]!
    if (arg === "--name" || arg === "--as") {
      rename = argv[++i]
      if (rename === undefined) throw new RelayUsage(`${CLI_NAME} claude attach ${arg} takes a handle`)
    } else if (arg.startsWith("--name=") || arg.startsWith("--as=")) rename = arg.slice(arg.indexOf("=") + 1)
    else if (target === undefined) target = arg
    else throw new RelayUsage(`${CLI_NAME} claude attach takes one session: <id|name> [--name N]`)
  }
  if (target === undefined) throw new RelayUsage(`${CLI_NAME} claude attach takes a background session: <id|name> [--name N]`)
  rename = rename?.replace(/^(?:local|me)\//, "")
  if (rename !== undefined) {
    if (!validHandle(rename)) throw new RelayUsage(`--name ${JSON.stringify(rename)} is not a valid agent handle`)
    await renameBackground(target, rename, env, err, bin, deps)
  }
  return runClaude(bin, ["attach", target], env, cwd)
}

/**
 * renames the endpoint of the background session `target` (its short id, or its name) to `to`, and the name its scp mount claims on resume; an id
 * in upper case is its short id unless a session has that exact name
 */
async function renameBackground(target: string, to: string, env: Env, err: (line: string) => void, bin: string, deps: ClaudeDeps): Promise<void> {
  const key = idCase(target)
  const agent = SHORT_ID.test(target) ? undefined : (await liveAgents(bin, env)).find((a) => a.name === target || a.sessionId === key)
  const short = SHORT_ID.test(key) && agent?.name !== target
  const id = agent?.id ?? (short ? key : undefined)
  const link = id ? join(bgDir(env), `${id}.json`) : undefined
  let config: { mcpServers?: { scp?: { env?: Record<string, string> } } } | undefined
  try {
    config = link ? JSON.parse(readFileSync(link, "utf8")) : undefined
  } catch {}
  const from = config?.mcpServers?.scp?.env?.SCP_NAME ?? (short ? undefined : target)
  if (!link || !config?.mcpServers?.scp?.env || from === undefined) {
    err(`${CLI_NAME} claude: ${target} was not started by ${CLI_NAME} claude --bg --name, so its name is unknown; run ${CLI_NAME} name ${to} in it`)
    return
  }
  if (from === to) return
  const code = await (deps.rename ?? renameEndpoint)(from, to)
  if (code !== 0) {
    err(`${CLI_NAME} claude: local/${from} keeps its name`)
    return
  }
  config.mcpServers.scp.env.SCP_NAME = to
  writeFileSync(link, `${JSON.stringify(config, null, 2)}\n`, { mode: 0o600 })
}

async function renameEndpoint(from: string, to: string): Promise<number> {
  return (await import("./main")).relayMain(["name", "--endpoint", `local/${from}`, to])
}

/** runs claude with the scp channel loaded and the terminal passed through, or in the background, or attached; resolves with its exit code */
export async function claudeCommand(
  argv: string[],
  env: Env = process.env,
  err: (line: string) => void = (line) => void process.stderr.write(`${line}\n`),
  cwd: string = safeCwd(),
  deps: ClaudeDeps = {},
): Promise<number> {
  if (argv[0] === "--help" || argv[0] === "-h") {
    process.stdout.write(CLAUDE_HELP)
    return 0
  }
  const out = deps.out ?? ((line: string) => void process.stdout.write(`${line}\n`))
  const bin = whichOnPath("claude", env)
  if (argv[0] === "attach") {
    if (!bin) throw new RelayUsage("claude is not on PATH")
    return attachCommand(argv.slice(1), env, err, cwd, bin, deps)
  }
  if (argv[0] === "ls" || argv[0] === "prune") return (await import("./claude-bg")).claudeBgCommand(argv[0], argv.slice(1), env, out, deps.bg)
  const { name, bg, root, under, args: typed } = claudeArgv(argv)
  const args = resumeCase(typed)
  if (!bin) throw new RelayUsage("claude is not on PATH")
  if (bg) {
    const objective = spawnObjective({}, undefined, "project", env)
    const attribution = await attribute("claude", { name, root, under, resume: resumes(args), objective }, env, cwd, err, deps.attribute)
    const prior = attribution || root ? undefined : await priorMount(args, env, bin)
    if (prior) return backgroundCommand(name ?? (prior.SCP_NAME || undefined), args, { ...env, ...prior }, cwd, bin, out, err)
    return backgroundCommand(name, args, attributed(env, attribution), cwd, bin, out, err, attribution)
  }
  const resume = resumeTarget(args)
  const live = resume === undefined ? undefined : (await liveAgents(bin, env)).find((agent) => agent.id === resume || agent.sessionId === resume)
  if (live) {
    err(`${CLI_NAME} claude: ${resume} is a live background session, already woken through claude-inbox; attaching to it (claude attach ${live.id})`)
    return runClaude(bin, ["attach", live.id], env, cwd)
  }
  const external = externalMcp(args)
  const hint = external ? undefined : args.includes("--strict-mcp-config") ? STRICT_HINT : mountHint(env, cwd)
  if (hint) throw new RelayUsage(hint)
  if (external) err(`${CLI_NAME} claude: using your --mcp-config; it needs the scp server with --channels for messages to wake this session`)
  const launchEnv = attributed(env, await attribute("claude", { name, root, under, resume: resumes(args) }, env, cwd, err, deps.attribute))
  return runClaude(
    bin,
    claudeLaunchArgs(args, namePrompt(name, args, launchEnv, cwd)),
    {
      // the root mark is consumed here: only a launcher that records a session keeps it
      ...Object.fromEntries(Object.entries(launchEnv).filter(([key]) => !CLAUDE_SESSION_ENV.includes(key) && key !== "SCP_ROOT")),
      ...(name !== undefined ? { SCP_NAME: name } : {}),
      [CHANNELS_ENV]: String(process.pid),
    },
    cwd,
  )
}

export const CLAUDE_HELP = `${CLI_NAME} claude [--name N | --as N] [--root] [--under ADDR] [--] [claude args...]   start Claude Code with the scp channel loaded, so peer messages wake it
${CLI_NAME} claude --bg [--name N] [--root] [--under ADDR] [--] [claude args...]   start it in the background (claude --bg) with an scp mount that claims N and
                                                 a grant, so it links under you; messages wake it through its inbox. Prints its short id and address
  --under ADDR links through the session claim to a local or cross-machine parent, without a grant; conflicts with --root.
  Run from an agent's shell, it links under that agent by itself, as under env $(${CLI_NAME} spawn-env --name N); a grant minted for
  it in $SCP_GRANT applies instead (your own spent grant is replaced), a resumed session keeps its place, --root starts it as a root.
  It then watches the session up to $SCP_CLAUDE_BG_CONFIRM_S (5 s; 0 never) until its endpoint claims it: one that dies as it
  starts, or a claude --bg that exits first, fails with why (the exit code or signal, and low free memory as the likely cause),
  and claude ls shows that session failed. It warns first when free memory is under 10%
${CLI_NAME} claude attach <id|name> [--name N]    claude attach, renaming its endpoint to N first
  --resume <id> of a live background session attaches to it: it is already woken through claude-inbox
${CLI_NAME} claude ls [--all] [--json]          the background sessions (--all: stopped ones too), orchestrators first, with their SCP role
                                                 (orchestrator: a root or one with workers; worker; unknown: no endpoint), endpoint, policy
                                                 (kept: why, or due: stop or remove) and cwd
${CLI_NAME} claude prune [--dry-run] [--stop-only] [--older-than <dur>]   stop the idle workers ${CLI_NAME} claude --bg started
                                                 now and remove them from claude agents, and the stopped ones whose endpoint is
                                                 gone: never a root, the caller's own session, one with live
                                                 workers or subagents, or one claude attach holds, that is not exactly
                                                 idle or that still runs a Bash tool command (kept: running a background
                                                 command), though a session busy only polling its inbox in a loop counts as idle,
                                                 and never claude rm --discard-unpushed or --force-remove-worktree. --older-than
                                                 (30m, 2h, 1d) replaces the thresholds; --stop-only removes nothing. Needs the broker
${CLI_NAME} claude prune --unhibernate-unrecorded [--dry-run]   clear the claude-bg hibernation of the endpoints of the
                                                 sessions ${CLI_NAME} claude --bg did not start; stops, removes and respawns nothing
  The broker does the same on its own, for the workers ${CLI_NAME} claude --bg started: idle without work one stops after
  $SCP_CLAUDE_BG_IDLE_AFTER_S (config.json claude_bg.idle_after_s), else the shared $SCP_IDLE_AFTER_S (lifecycle.idle_after_s;
  600 s, Infinity never), a done (or handed back) one after
  $SCP_CLAUDE_BG_STOP_AFTER_S (120 s) when sooner, and it leaves claude agents as it stops: $SCP_CLAUDE_BG_REMOVE is
  on_stop (the default; 1 and true mean it too), historic (removed only once its endpoint is historic) or 0 (the broker never removes);
  config.json claude_bg {stop_after_s, remove} sets those. $SCP_HISTORIC_AFTER_S (historic_after_s) sets
  when an agent turns historic.
  A stopped or removed worker keeps its endpoint and mail: a message that arrives after the stop respawns it (unread mail
  it already had does not), or resumes it in its directory after a removal
`

const SIGNALS: Partial<Record<NodeJS.Signals, number>> = { SIGHUP: 1, SIGINT: 2, SIGKILL: 9, SIGTERM: 15 }
const signalNumber = (signal: NodeJS.Signals): number | undefined => SIGNALS[signal]
