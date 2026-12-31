import { spawnSync } from "node:child_process"
import { CLI_NAME } from "@scp-dev/core"
import { TOOLS } from "@scp-dev/mcp"
import { parse } from "smol-toml"
import { createHash } from "node:crypto"
import {
  chmodSync,
  copyFileSync,
  existsSync,
  lstatSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  readlinkSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  unlinkSync,
  writeFileSync,
} from "node:fs"
import { homedir, tmpdir } from "node:os"
import { basename, dirname, isAbsolute, join, resolve } from "node:path"
import { parseArgs } from "node:util"
import agyTools from "../../spec/schema/cli/agy-tools.json" with { type: "json" }
import { RelayUsage } from "./common"
import { codexCommands, codexHookConfig, codexHooksUnchanged, mergeCodexHooks } from "./codex-hooks"
import {
  AGY_HOOK_SET,
  agyHookSet,
  BLOCK_STOP,
  checkSurrogates,
  claudeVersionFile,
  hasOurHooks,
  type HookLaunch,
  hookEntries,
  kimiHookRules,
  mergeHooks,
  musePlugin,
  opencodePlugin,
  readSettingsText,
  shellQuote,
} from "./hooks"
import { goneClientLine, goneClients, hooksTarget } from "./install"
import { gitToplevel } from "./identity"
import { type Mount, type NativeMode, mountMode, mountVars, mountWith, nativeAsked, nativeHook, nativeMode, nativeSwarm, pinMode } from "./native"
import { kimiHooks, kimiHooksToml, kimiOurs } from "./kimi"
import { launcher } from "./launcher"
import { executable, pathCandidates, whichOnPath } from "./path-lookup"
import { shimArgv } from "./win-shim"
import { coworkSetup } from "./cowork"
import { CLAUDE_DESKTOP_HELP, claudeDesktopSetup, parseClaudeDesktopArgs } from "./mcpb"
import { policyPath } from "@scp-dev/broker"
import { applyFreshHandles, initialHandles } from "./handles"
import { type HandleMode, type JoinMode, setSetupConfig } from "./relay"

export { pathCandidates, whichOnPath }

type Env = Record<string, string | undefined>
type Json = Record<string, unknown>

export const SETUP_HARNESSES = ["claude", "codex", "opencode", "grok", "muse", "agy", "kimi"] as const
export type SetupHarness = (typeof SETUP_HARNESSES)[number]
type Hooked = "claude" | "codex" | "opencode" | "agy" | "muse" | "kimi"

const SERVER = "scp"
const HOOKED = new Set<SetupHarness>(["claude", "codex", "opencode", "agy", "muse", "kimi"])
const VERIFY_TIMEOUT_MS = 60_000

export const SETUP_HELP = `${CLI_NAME} setup [--cowork] [--write] [--no-hooks] [--block-stop-on-unread] [--join auto|manual] [--handles code|folder] [--undo] [--bin PATH] [--harness H] [--engine auto|ts|native]
  mounts the relay MCP shim in every installed harness (claude, codex, opencode, grok, muse, agy, kimi) at user scope, running
  the ${CLI_NAME} PATH finds (by that path) or --bin, and installs the relay hooks at user scope (Muse's as a plugin). Prints
  the plan; --write applies it (each file backed up next to itself as <file>.bak-<time>, its mode kept), then checks
  each harness's own MCP listing. Rerunning changes nothing.
  The hooks report activity and hand the model new messages after tools and with prompts (with prompts only for Kimi).
  A stop names each unanswered request once and is held while a require_reply request waits. --block-stop-on-unread
  also holds it while messages are unread. Without it a hooks file keeps the stop hook it has. ${CLI_NAME} spawn returns
  at once from an agent's shell. Claude Code, Codex, Grok and Muse can wait up to 600 s at a stop for worker messages
  or handbacks (hooks install --push-wait). Only interactive Kimi sessions continue a held stop, once per turn.
  In print mode (kimi -p), Kimi drops a denied stop. Messages arrive with the next prompt.
  Kimi stops never wait for workers. The hook cannot tell the modes apart and a wait would hang kimi -p.
  --no-hooks mounts the MCP shim only.
  --join auto (the default) puts every hooked session on the relay when it starts; --join manual keeps a session off it
  until it runs ${CLI_NAME} join <name> (or calls relay_join); saved in ~/.config/scp/config.json with --write.
  --handles code gives short codes to Claude Code sessions and workers started with ${CLI_NAME} spawn.
  Codex and other harnesses keep folder names for now because the broker cannot yet reclaim their resumed sessions
  by session ID in every setup. Claude Code keeps its folder name unless swarm's hooks are installed in its settings.
  Both ${CLI_NAME} up and ${CLI_NAME} setup --write install hooks. Only setup accepts --no-hooks.
  Use --handles folder for names like claude-fern. Save the choice with --write. Stored names stay the same.
  --engine auto uses a matching native hook client when installed; ts forces Node, native requires it.
  SCP_ENGINE sets the default engine; SCP_HOOK_BIN overrides the native binary path.
  Every mount runs the native swarm's mcp directly (no node stays resident) when one matching this CLI is installed or
  SCP_SWARM_BIN names it, and the broker it starts is the native one; without one the mounts run through node.
  SCP_NATIVE=0 keeps the node mounts and the TypeScript broker; SCP_NATIVE=mcp mounts the native server but keeps the
  TypeScript broker.
  --undo removes only what setup added (it keeps a list in ~/.config/scp/setup.json), its hooks too unless --no-hooks.
  The Claude Code and codex hooks and every mount run ${CLI_NAME} by absolute paths (a node script as absolute node plus its
  real path), since desktop apps start them without your shell's PATH; rerun setup after moving or upgrading node or ${CLI_NAME}.
  --cowork builds only the Cowork plugin zip in SCP state, without --write. Upload it in Claude: Customize, Plugins,
  Add, Upload plugin. Cloud sessions run the pinned CLI through npx; scheduled tasks do not wake.
  ${CLI_NAME} setup claude-desktop builds the Claude desktop chat extension (see its --help).`

/** where a harness's binary was found, from PATH or its usual install location */
const KNOWN: Record<SetupHarness, string[]> = {
  claude: [".local/bin/claude", ".claude/local/claude"],
  codex: [".local/bin/codex"],
  opencode: [".opencode/bin/opencode", ".local/bin/opencode"],
  grok: [".grok/bin/grok", ".local/bin/grok"],
  muse: [".local/bin/muse"],
  agy: [".local/bin/agy"],
  kimi: [".kimi-code/bin/kimi", ".local/bin/kimi"],
}

export interface RunResult {
  code: number
  output: string
  timedOut: boolean
}

export type Runner = (argv: string[], cwd?: string) => RunResult

export interface SetupOptions {
  cowork?: boolean
  engine?: "auto" | "ts" | "native"
  write?: boolean
  fromUp?: boolean
  undo?: boolean
  /** false: the MCP shim only (--no-hooks); the hooks are installed, or with `undo` removed, otherwise */
  hooks?: boolean
  blockStop?: boolean
  bin?: string
  harness?: string
  /** how hooked sessions join the relay, saved in the config */
  join?: JoinMode
  handles?: HandleMode
}

export interface SetupDeps {
  checkCodex?: (bin: string, target: HookTarget, reviewShown: boolean) => void
  env: Env
  cwd: string
  out: (line: string) => void
  err?: (line: string) => void
  version?: string
  now?: Date
  which?: (name: string) => string | undefined
  run?: Runner
  policyDir?: string
  verifyTimeoutMs?: number
  /** where T3 Code is installed (default {@link detectT3}) */
  t3?: () => string | undefined
}

function home(env: Env): string {
  return env.HOME || homedir()
}

export function runCommand(argv: string[], env: Env, cwd?: string, timeout = VERIFY_TIMEOUT_MS): RunResult {
  try {
    const command = shimArgv(argv, env)
    if ("problem" in command) return { code: 127, output: command.problem, timedOut: false }
    const result = spawnSync(command.argv[0]!, command.argv.slice(1), {
      cwd,
      env,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      timeout,
    })
    const timedOut = (result.error as NodeJS.ErrnoException | undefined)?.code === "ETIMEDOUT"
    return {
      code: result.status ?? (timedOut ? 124 : 127),
      output: `${result.stdout ?? ""}${result.stderr ?? ""}${result.error ? message(result.error) : ""}`,
      timedOut,
    }
  } catch (error) {
    return { code: 127, output: error instanceof Error ? error.message : String(error), timedOut: false }
  }
}

/** the installed harnesses and the binary each one runs */
export function detectHarnesses(env: Env, which: (name: string) => string | undefined, platform = process.platform): Map<SetupHarness, string> {
  const found = new Map<SetupHarness, string>()
  for (const harness of SETUP_HARNESSES) {
    const path =
      which(harness) ?? KNOWN[harness].flatMap((rel) => pathCandidates(join(home(env), rel), platform, env)).find((file) => executable(file, platform))
    if (path) found.set(harness, path)
  }
  return found
}

/** where T3 Code is: t3 on PATH or $SCP_T3_BIN, else the desktop app, else its data directory */
export function detectT3(env: Env, which: (name: string) => string | undefined, exists: (path: string) => boolean = existsSync): string | undefined {
  const bin = which("t3") ?? (env.SCP_T3_BIN && executable(env.SCP_T3_BIN) ? env.SCP_T3_BIN : undefined)
  return bin ?? ["/Applications/T3 Code.app", join(home(env), "Applications", "T3 Code.app"), env.T3CODE_HOME || join(home(env), ".t3")].find(exists)
}

function configHome(env: Env): string {
  return env.XDG_CONFIG_HOME || join(home(env), ".config")
}

/** the user-level file that holds a harness's MCP servers */
export function mcpFile(harness: SetupHarness, env: Env): string {
  switch (harness) {
    case "claude":
      return env.CLAUDE_CONFIG_DIR ? join(env.CLAUDE_CONFIG_DIR, ".claude.json") : join(home(env), ".claude.json")
    case "codex":
      return join(env.CODEX_HOME || join(home(env), ".codex"), "config.toml")
    case "grok":
      return join(home(env), ".grok", "config.toml")
    case "muse":
      return join(configHome(env), "muse", "settings.json")
    case "agy":
      return join(home(env), ".gemini", "config", "mcp_config.json")
    case "kimi":
      return join(kimiHome(env), "mcp.json")
    case "opencode": {
      const dir = join(configHome(env), "opencode")
      const files = ["opencode.json", "opencode.jsonc", "config.json"].map((name) => join(dir, name)).filter((file) => existsSync(file))
      const unreadable = files.find((file) => {
        try {
          readJson(file)
          return false
        } catch {
          return true
        }
      })
      const mounted = files.find((file) => !unreadable && Boolean((readJson(file)?.mcp as Json | undefined)?.[SERVER]))
      return unreadable ?? mounted ?? files[0] ?? join(dir, "opencode.json")
    }
  }
}

/** Kimi's data directory, which holds its config.toml and mcp.json */
export function kimiHome(env: Env): string {
  return env.KIMI_CODE_HOME || join(home(env), ".kimi-code")
}

export function setupSkip(harness: SetupHarness, env: Env): string | undefined {
  if (harness !== "kimi") return
  const dir = kimiHome(env)
  try {
    if (statSync(dir).isDirectory()) return
  } catch {}
  return `skipped, no Kimi Code home at ${tilde(dir, env)}: if this \`kimi\` is Kimi Code, run it once and rerun setup (the Python kimi-cli is not supported).`
}

export function agySettingsFile(env: Env): string {
  return join(home(env), ".gemini", "antigravity-cli", "settings.json")
}

/** what setup added, so --undo removes only that */
export function manifestFile(env: Env): string {
  return join(configHome(env), "scp", "setup.json")
}

function museInstalledFile(env: Env): string {
  return join(env.XDG_DATA_HOME || join(home(env), ".local", "share"), "muse", "plugins", "installed.json")
}

const isObject = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value)

/** a JSON object file: undefined when missing, {} when empty */
function readJson(file: string): Json | undefined {
  if (!existsSync(file)) return undefined
  const text = readFileSync(file, "utf8")
  if (!text.trim()) return {}
  const parsed = JSON.parse(text) as unknown
  if (!isObject(parsed)) throw new Error("not a JSON object")
  return parsed
}

function readToml(file: string): Json | undefined {
  if (!existsSync(file)) return undefined
  return parse(readFileSync(file, "utf8")) as Json
}

/** the scp entry a harness has now */
export function mountedEntry(harness: SetupHarness, file: string): Json | undefined {
  const config = harness === "codex" || harness === "grok" ? readToml(file) : readJson(file)
  const table = config?.[harness === "codex" || harness === "grok" ? "mcp_servers" : harness === "opencode" ? "mcp" : "mcpServers"]
  const entry = isObject(table) ? table[SERVER] : undefined
  return isObject(entry) ? entry : undefined
}

export function entryArgv(harness: SetupHarness, entry: Json): string[] {
  if (harness === "opencode") return Array.isArray(entry.command) ? entry.command.map(String) : []
  return [String(entry.command ?? ""), ...(Array.isArray(entry.args) ? entry.args.map(String) : [])]
}

function entryEnabled(harness: SetupHarness, entry: Json): boolean {
  if (harness === "agy") return entry.disabled !== true
  return entry.enabled !== false
}

/** the harnesses whose mount setup writes into their file itself, since they have no `mcp add` */
const FILE_MOUNTED = new Set<SetupHarness>(["opencode", "muse", "kimi"])

/** the type a local mount has in harnesses whose entries carry one */
const LOCAL_TYPE: Partial<Record<SetupHarness, string>> = { claude: "stdio", opencode: "local", muse: "stdio" }
/** keys of a remote server entry, dropped when a JSON entry becomes the local mount */
const REMOTE_KEYS = ["url", "httpUrl", "serverUrl", "headers", "oauth"]

/** the key of an entry's environment */
const envKey = (harness: SetupHarness): string => (harness === "opencode" ? "environment" : "env")

/** an entry's string variables */
function entryVars(harness: SetupHarness, entry: Json | undefined): Record<string, string> {
  const vars = entry?.[envKey(harness)]
  return isObject(vars) ? Object.fromEntries(Object.entries(vars).filter((pair): pair is [string, string] => typeof pair[1] === "string")) : {}
}

/** whether an entry's variables are the ones a native mount sets: SCP_NATIVE=1 or mcp, with SCP_CLI_ARGV */
const nativeVars = (vars: Record<string, string>): boolean => mountMode(vars) !== "off" && vars.SCP_CLI_ARGV !== undefined

/** the MCP server a harness's user mount runs: `native` with the SCP_NATIVE mode it keeps, else `node` */
export type MountEngine = { harness: SetupHarness; engine: "native" | "node"; mode: NativeMode }

/** the engine of each harness's user mount (native: its command is the server, `<bin> mcp`, with SCP_NATIVE=1 or mcp), leaving out harnesses with none or an unreadable file */
export function mountEngines(env: Env): MountEngine[] {
  return SETUP_HARNESSES.flatMap((harness) => {
    let entry: Json | undefined
    try {
      entry = mountedEntry(harness, mcpFile(harness, env))
    } catch {
      return []
    }
    if (!entry) return []
    const vars = entryVars(harness, entry)
    const native = entryArgv(harness, entry)[1] === "mcp" && mountMode(vars) !== "off"
    return [{ harness, engine: native ? "native" : "node", mode: native ? mountMode(vars) : "off" }]
  })
}

/** whether `entry` is the local mount `mount` (a bare argv: one with no variables of its own), enabled */
function entryRight(harness: SetupHarness, entry: Json, mount: Mount | string[]): boolean {
  const { argv, env } = Array.isArray(mount) ? { argv: mount, env: {} } : mount
  const type = LOCAL_TYPE[harness]
  const local = !["url", "httpUrl", "serverUrl"].some((key) => key in entry) && (entry.type === undefined || type === undefined || entry.type === type)
  const vars = entryVars(harness, entry)
  return (
    local &&
    entryEnabled(harness, entry) &&
    entryArgv(harness, entry).join("\0") === argv.join("\0") &&
    Object.entries(env).every(([key, value]) => vars[key] === value)
  )
}

const withoutRemote = (entry: Json): Json => Object.fromEntries(Object.entries(entry).filter(([key]) => !REMOTE_KEYS.includes(key)))

/** the words after `mcp` in a harness's mount */
const mountWords = (harness: SetupHarness): string[] => ["--harness", harness, ...(harness === "claude" ? ["--channels"] : [])]

/** a harness's mount: the native `swarm mcp` when `native` names it, told that `launch` starts this CLI; else `launch` with `mcp` */
export function setupMount(harness: SetupHarness, launch: string[], native: string | undefined, env: Env): Mount {
  return mountWith(native, launch, mountWords(harness), env)
}

/** relay messaging tools for spawned Claude and Grok workers */
export const MESSAGING_TOOLS = [
  "relay_send",
  "relay_ask",
  "relay_ask_wait",
  "relay_reply",
  "relay_inbox",
  "relay_list",
  "relay_peers",
  "relay_publish",
  "relay_subscribe",
  "relay_whoami",
  "relay_set_status",
  "relay_set_now",
  "relay_set_title",
]

const AGY_TOOLS = agyTools.options[agyTools.active as keyof typeof agyTools.options]

export function agyRules(): string[] {
  return AGY_TOOLS.map((tool) => `mcp(${SERVER}/${tool})`)
}

function agySettings(file: string) {
  let text: string | undefined
  let config: Json = {}
  if (existsSync(file)) {
    text = readSettingsText(file)
    let parsed: unknown
    try {
      parsed = text.trim() ? JSON.parse(text) : {}
    } catch {
      throw new Error("it is not valid JSON")
    }
    checkSurrogates(text)
    if (!isObject(parsed)) throw new Error("not a JSON object")
    if (parsed.permissions !== undefined) {
      const raw = uniqueField(text, "permissions")
      if (isObject(parsed.permissions) && parsed.permissions.allow !== undefined) uniqueField(raw, "allow")
    }
    config = parsed
  }
  const permissions = config.permissions ?? {}
  if (!isObject(permissions)) throw new Error("its permissions key is not an object")
  const allow = permissions.allow ?? []
  if (!Array.isArray(allow)) throw new Error("its permissions.allow is not a list")
  return { text, config, permissions, allow }
}

export function agyAllow(file: string): string[] {
  return agySettings(file).allow.filter((rule): rule is string => typeof rule === "string")
}

export const unreadableAgy = (file: string, reason: unknown) => `could not read agy settings in ${file} (${message(reason)}). They may still allow relay tools`

function glob(pattern: string, value: string): boolean {
  let p = 0
  let at = 0
  let star = -1
  let retry = 0
  while (at < value.length) {
    if (pattern[p] === "*") {
      star = p++
      retry = at
    } else if (pattern[p] === "?" || pattern[p] === value[at]) {
      p++
      at++
    } else if (star >= 0) {
      p = star + 1
      at = ++retry
    } else return false
  }
  while (pattern[p] === "*") p++
  return p === pattern.length
}

function covers(rule: string, tool: string): boolean {
  const lower = rule.trim().toLowerCase()
  if (!lower.startsWith("mcp(") || !lower.endsWith(")")) return false
  const pattern = lower.slice(4, -1).trim()
  const slash = pattern.indexOf("/")
  return slash < 0 ? glob(pattern, SERVER) : glob(pattern.slice(0, slash).trim(), SERVER) && glob(pattern.slice(slash + 1).trim(), tool)
}

export function strayAgyRules(allow: unknown[]): string[] {
  const extra = TOOLS.filter(({ name }) => !AGY_TOOLS.includes(name))
  return [...new Set(allow.filter((rule): rule is string => typeof rule === "string" && extra.some(({ name }) => covers(rule, name))))]
}

export const spawnRules = (rules: string[]): string[] => [...new Set(rules.filter((rule) => covers(rule, "relay_spawn")))]

export const allowsAgyTools = (rules: string[]) => AGY_TOOLS.every((tool) => rules.some((rule) => covers(rule, tool)))

const spawnWarning = (rules: string[], tail = ""): string =>
  `${rules.join(" ")} outside setup's allow list${tail} (relay_spawn lets agy run any command without a prompt)`

function shellWord(word: string): string {
  return /^[A-Za-z0-9._/=@:<>-]+$/.test(word) ? word : `'${word.replaceAll("'", "'\\''")}'`
}

function tilde(text: string, env: Env): string {
  const prefix = home(env).replace(/\/+$/, "")
  return prefix.length > 1 ? text.replaceAll(`${prefix}/`, "~/") : text
}

function stamp(now: Date): string {
  const pad = (n: number) => String(n).padStart(2, "0")
  return `${now.getFullYear()}${pad(now.getMonth() + 1)}${pad(now.getDate())}${pad(now.getHours())}${pad(now.getMinutes())}${pad(now.getSeconds())}`
}

/** the file a path's symlinks lead to, followed even when the last link dangles */
function resolved(file: string): string {
  let path = file
  for (let hops = 0; hops < 40; hops++) {
    let link: boolean
    try {
      link = lstatSync(path).isSymbolicLink()
    } catch {
      return path
    }
    if (!link) return path
    path = resolve(dirname(path), readlinkSync(path))
  }
  throw new Error(`${file}: too many levels of symlinks`)
}

/**
 * Why `file` cannot be written, if it cannot: a symlink whose target is missing is written through when the target's directory
 * exists, and refused when a harness CLI does the write, since the CLI would put a plain file where the link was.
 */
function linkProblem(file: string, byCli: boolean): string | undefined {
  let target: string
  try {
    target = resolved(file)
  } catch (error) {
    return message(error)
  }
  if (target === file || existsSync(target)) return undefined
  if (byCli) return `${file} is a symlink to ${target}, which does not exist, and the harness CLI would replace the link; create ${target} or remove the link`
  if (!existsSync(dirname(target))) return `${file} is a symlink to ${target}, whose directory does not exist; create it or remove the link`
  return undefined
}

function removeWithBackup(target: string, now: Date): string {
  const saved = backup(target, now)
  unlinkSync(target)
  return saved
}

/** a copy of `file` next to it as `<file>.bak-<time>`, with its mode */
function backup(file: string, now: Date): string {
  const stamped = `${file}.bak-${stamp(now)}`
  let path = stamped
  for (let n = 2; existsSync(path); n++) path = `${stamped}-${n}`
  copyFileSync(file, path)
  chmodSync(path, statSync(file).mode & 0o7777)
  return path
}

/**
 * `content` over `target` (through its symlinks) via a temp file and rename, after a backup unless `keep` is false, keeping its
 * mode (`mode` for a new file)
 */
function writeFile(target: string, content: string, now: Date, options: { keep?: boolean; mode?: number } = {}): string | undefined {
  const file = resolved(target)
  let saved: string | undefined
  let mode = options.mode ?? 0o600
  if (existsSync(file)) {
    mode = statSync(file).mode & 0o7777
    if (options.keep !== false) saved = backup(file, now)
  } else if (file !== target && !existsSync(dirname(file))) {
    throw new Error(`${target} is a symlink to ${file}, whose directory does not exist`)
  } else mkdirSync(dirname(file), { recursive: true })
  const temp = join(dirname(file), `.${basename(file)}.tmp-${process.pid}`)
  try {
    writeFileSync(temp, content, { mode })
    chmodSync(temp, mode)
    renameSync(temp, file)
  } catch (error) {
    try {
      unlinkSync(temp)
    } catch {}
    throw error
  }
  return saved
}

/**
 * Runs harness CLI commands that edit `target`: backed up first, its mode put back afterwards whatever happens.
 * When a later command fails, `rollback` puts back what the earlier ones changed.
 */
function runEditing(target: string, now: Date, run: Runner, commands: string[][], rollback: string[][] = []): string | undefined {
  const file = resolved(target)
  const before = existsSync(file) ? statSync(file).mode & 0o7777 : undefined
  const saved = before === undefined ? undefined : backup(file, now)
  try {
    for (const [index, argv] of commands.entries()) {
      const result = run(argv)
      if (result.code === 0) continue
      const failed = `${basename(argv[0]!)} ${argv.slice(1, 3).join(" ")} exited ${result.code}: ${lastLine(result.output)}`
      if (index === 0 || !rollback.length) throw new Error(failed)
      const undone = rollback.every((step) => run(step).code === 0)
      throw new Error(`${failed}; ${undone ? "the previous mount is back" : `putting the previous mount back failed too, it is in ${saved}`}`)
    }
  } finally {
    if (before !== undefined && existsSync(file) && (statSync(file).mode & 0o7777) !== before) chmodSync(file, before)
  }
  return saved
}

function lastLine(text: string): string {
  return stripAnsi(text).trim().split("\n").filter(Boolean).at(-1) ?? "no output"
}

function stripAnsi(text: string): string {
  return text.replace(/\x1b\[[0-9;]*[A-Za-z]/g, "").replace(/\[[0-9;]*m/g, "")
}

function indentOf(text: string): string | number {
  return /\n([ \t]+)["}\]]/.exec(text)?.[1] ?? 2
}

function jsonText(original: string | undefined, value: Json): string {
  return `${JSON.stringify(value, null, original ? indentOf(original) : 2)}\n`
}

const message = (error: unknown) => (error instanceof Error ? error.message : String(error))

const SECRET_KEYS = new Set(["env", "environment", "headers", "http_headers"])

/** `value` with the values of its env and header maps hidden, for printing */
function redacted(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(redacted)
  if (!isObject(value)) return value
  return Object.fromEntries(
    Object.entries(value).map(([key, inner]) => [
      key,
      SECRET_KEYS.has(key) && isObject(inner) ? Object.fromEntries(Object.keys(inner).map((name) => [name, "<kept>"])) : redacted(inner),
    ]),
  )
}

/** a harness command as the plan prints it: --env values and add-json's env hidden */
function shown(argv: string[]): string {
  const words = [basename(argv[0]!), ...argv.slice(1)].map((word, index, all) => {
    if (all[index - 1] === "--env") return `${word.split("=")[0]}=<kept>`
    if (all[2] === "add-json" && index === all.length - 1) return JSON.stringify(redacted(JSON.parse(word)))
    return word
  })
  return `$ ${words.map(shellWord).join(" ")}`
}

type Kind = "mcp" | "rules" | "hooks"

/** one thing setup added: a mount, agy rules, or a hooks file (whose hooks it merged in, or which it created) */
export interface Added {
  harness: SetupHarness
  kind: Kind
  file: string
  rules?: string[]
  blank?: string
  created?: "file" | "permissions" | "allow" | "permissions:null" | "allow:null"
  /** User copies that must survive a retry while removing duplicates. */
  retained?: string[]
}

export function readManifest(env: Env): Added[] {
  const config = readJson(manifestFile(env))
  if (config === undefined) return []
  if (!Array.isArray(config.added)) throw new Error("its added key is not a list")
  for (const [at, item] of config.added.entries())
    if (isObject(item) && item.rules !== undefined && !(Array.isArray(item.rules) && item.rules.every((rule) => typeof rule === "string")))
      throw new Error(`its added key holds rules for ${typeof item.file === "string" ? item.file : `item ${at}`} that are not a list of strings`)
  return config.added.filter(
    (item): item is Added => isObject(item) && typeof item.harness === "string" && typeof item.kind === "string" && typeof item.file === "string",
  )
}

const sameItem = (a: Added, b: Added) => a.harness === b.harness && a.kind === b.kind && a.file === b.file

export function writeManifest(env: Env, now: Date, change: (added: Added[]) => Added[]) {
  const file = manifestFile(env)
  const next = change(readManifest(env))
  if (next.length) writeFile(file, `${JSON.stringify({ version: 1, added: next }, null, 2)}\n`, now, { keep: false })
  else if (existsSync(file)) unlinkSync(file)
}

type InstallItem = Added & { clearCreated?: boolean }

const remember = (pending: InstallItem) => (added: Added[]) => {
  const { clearCreated, ...item } = pending
  const existing = added.find((other) => sameItem(other, item))
  if (!existing) return [...added, item]
  if (item.rules) {
    existing.rules = item.rules
    if (item.created) existing.created = item.created
    else delete existing.created
    if (item.blank !== undefined) existing.blank = item.blank
    else delete existing.blank
    if (item.retained) existing.retained = item.retained
    else delete existing.retained
  } else if (item.created === "file") existing.created = "file"
  else if (clearCreated) delete existing.created
  return added
}

const forget = (item: Added) => (added: Added[]) => added.filter((other) => !sameItem(other, item))

interface Step {
  harness: SetupHarness
  label: string
  file: string
  plan: string[]
  afterWrite?: string[]
  apply: () => string | undefined
  manifest?: ((added: Added[]) => Added[]) | undefined
  /** after a failed apply: what of the step is on disk anyway, which the manifest then records */
  landed?: () => string | undefined
}

/** the hooks a harness gets: the file, the installer it follows, and whether its stop is held */
interface HookTarget {
  kind: Hooked
  file: string
  blockStop: boolean
  launch: HookLaunch
}

interface Plan {
  steps: Step[]
  lines: { harness: SetupHarness; text?: string; step?: Step }[]
  problems: number
  warnings: Set<SetupHarness>
  codexReview?: boolean
  fromUp?: boolean
  agyRemovals?: string[]
  hooks: Map<SetupHarness, HookTarget>
}

interface Ctx {
  env: Env
  cwd: string
  now: Date
  run: Runner
  found: Map<SetupHarness, string>
  added: Added[]
  wanted: SetupHarness[]
  blockStop: boolean
  native?: string
  /** the argv prefix the Claude Code and codex hooks run, which desktop apps start without the login shell's PATH */
  hookLaunch?: string[]
}

function note(plan: Plan, harness: SetupHarness, text: string) {
  plan.lines.push({ harness, text })
}

/** a note for something setup could not do: the run then exits non-zero */
function problem(plan: Plan, harness: SetupHarness, text: string) {
  plan.problems++
  note(plan, harness, `! ${text}`)
}

function warn(plan: Plan, harness: SetupHarness, text: string) {
  plan.warnings.add(harness)
  note(plan, harness, `! ${text}`)
}

function addStep(plan: Plan, step: Step) {
  plan.steps.push(step)
  plan.lines.push({ harness: step.harness, step })
}

/** recheck tracked Kimi files even when the plan found our entry */
function installItem(ctx: Ctx, item: Added, present: boolean): Added | undefined {
  return !present || (item.harness === "kimi" && ctx.added.some((other) => sameItem(other, item))) ? item : undefined
}

function fileInstall(item: InstallItem | undefined, launch: HookLaunch | undefined, apply: Step["apply"]): Pick<Step, "apply" | "manifest"> {
  if (item?.harness !== "kimi") return { apply, manifest: item && remember(item) }
  return {
    apply: () => {
      const missing = !existsSync(item.file)
      const ours = !missing && (launch ? hasHooks("kimi", item.file, launch) : mountedEntry("kimi", item.file) !== undefined)
      const saved = apply()
      if (missing && !saved) item.created = "file"
      else if (!ours) item.clearCreated = true
      return saved
    },
    manifest: remember(item),
  }
}

/** the new text after `edit`, null to remove the file, undefined for no change */
function editedJson(file: string, edit: (config: Json) => Json | undefined, removeIf?: (next: Json) => boolean): string | null | undefined {
  const target = resolved(file)
  const original = existsSync(target) ? readFileSync(target, "utf8") : undefined
  const config = readJson(target) ?? {}
  const next = edit(config)
  if (original !== undefined && removeIf?.(next ?? config)) return null
  if (!next) return undefined
  const content = jsonText(original, next)
  return content === original ? undefined : content
}

/** a planned JSON edit; applying it reads the file again, so a write made since the plan is kept */
function jsonEdit(file: string, edit: (config: Json) => Json | undefined, now: Date, removeIf?: (next: Json) => boolean) {
  const planned = editedJson(file, edit, removeIf)
  if (planned === undefined) return undefined
  return {
    remove: planned === null,
    apply: () => {
      const content = editedJson(file, edit, removeIf)
      if (content === null) return removeWithBackup(resolved(file), now)
      return content === undefined ? undefined : writeFile(file, content, now)
    },
  }
}

/** the keys of a mount each harness CLI's `mcp add` writes; it drops the others */
const CLI_KEEPS: Record<"codex" | "grok" | "agy", Set<string>> = {
  codex: new Set(["command", "args", "env", "enabled"]),
  grok: new Set(["command", "args", "env", "enabled"]),
  agy: new Set(["command", "args", "env", "disabled"]),
}

/** Claude's local-scope scp entries (in ~/.claude.json projects) and project-scope ones (a project's .mcp.json) */
function claudeShadows(file: string, cwd: string): string[] {
  const found: string[] = []
  let projects: unknown
  try {
    projects = readJson(resolved(file))?.projects
  } catch {
    return found
  }
  const dirs = new Set<string>([gitToplevel(cwd) ?? cwd])
  if (isObject(projects)) {
    for (const [dir, project] of Object.entries(projects)) {
      dirs.add(dir)
      if (isObject(project) && isObject(project.mcpServers) && project.mcpServers[SERVER] !== undefined)
        found.push(`a local-scope ${SERVER} for ${dir} (in ${file})`)
    }
  }
  for (const dir of dirs) {
    try {
      const servers = readJson(join(dir, ".mcp.json"))?.mcpServers
      if (isObject(servers) && servers[SERVER] !== undefined) found.push(`a project-scope ${SERVER} in ${join(dir, ".mcp.json")}`)
    } catch {}
  }
  return found
}

/** the mount step for one harness, or a note when it is already in place */
function planMount(plan: Plan, harness: SetupHarness, mount: Mount, ctx: Ctx) {
  const { now, run } = ctx
  const cli = ctx.found.get(harness)!
  const file = mcpFile(harness, ctx.env)
  const { argv } = mount
  const blocked = linkProblem(file, !FILE_MOUNTED.has(harness))
  if (blocked) {
    problem(plan, harness, `mcp: skipped, ${blocked}`)
    return
  }
  let entry: Json | undefined
  try {
    entry = mountedEntry(harness, file)
  } catch (error) {
    problem(plan, harness, `mcp: skipped, ${file} is unreadable (${message(error)}); fix it or rerun after`)
    return
  }
  if (harness === "claude")
    for (const shadow of claudeShadows(file, ctx.cwd)) note(plan, harness, `mcp: warning, ${shadow}: in that project it is used instead of the user mount`)
  const had = entryVars(harness, entry)
  const pinned = pinMode(had, ctx.env)
  if (entry && entryRight(harness, entry, mount) && pinned === had) {
    note(plan, harness, `mcp: up to date in ${file}`)
    return
  }
  const current = entry ? entryArgv(harness, entry) : undefined
  const revars = mount.native || nativeVars(had)
  const vars = revars ? mountVars(pinned, mount) : pinned
  const withVars: Json = revars || pinned !== had ? { [envKey(harness)]: vars } : {}
  const item = installItem(ctx, { harness, kind: "mcp", file }, entry !== undefined)
  const verb = entry
    ? `update ${SERVER} (now: ${current?.map(shellWord).join(" ") || "unparsed"}${entryEnabled(harness, entry) ? "" : ", disabled; setup enables it"})`
    : `add ${SERVER}`
  const dropped = REMOTE_KEYS.filter((key) => entry && key in entry)
  const landed = () => {
    try {
      return mountedEntry(harness, file) ? "the mount it wrote" : undefined
    } catch {
      return undefined
    }
  }
  const cliStep = (commands: string[][], rollback: string[][] = []) =>
    addStep(plan, {
      harness,
      label: "mcp",
      file,
      plan: [`${verb} in ${file}`, ...commands.map(shown)],
      apply: () => runEditing(file, now, run, commands, rollback),
      manifest: item && remember(item),
      landed,
    })
  switch (harness) {
    case "claude": {
      if (!entry) {
        cliStep([
          Object.keys(mount.env).length
            ? [cli, "mcp", "add-json", "--scope", "user", SERVER, JSON.stringify({ type: LOCAL_TYPE.claude, command: argv[0], args: argv.slice(1), env: vars })]
            : [cli, "mcp", "add", "--scope", "user", SERVER, "--", ...argv],
        ])
        return
      }
      const merged = { ...withoutRemote(entry), type: LOCAL_TYPE.claude, command: argv[0], args: argv.slice(1), ...withVars }
      if (dropped.length) note(plan, harness, `mcp: the update drops ${dropped.join(", ")} from the entry; the backup keeps them`)
      cliStep(
        [
          [cli, "mcp", "remove", "--scope", "user", SERVER],
          [cli, "mcp", "add-json", "--scope", "user", SERVER, JSON.stringify(merged)],
        ],
        [[cli, "mcp", "add-json", "--scope", "user", SERVER, JSON.stringify(entry)]],
      )
      return
    }
    case "codex":
    case "grok":
    case "agy": {
      const raw = isObject(entry?.env) ? Object.entries(entry.env) : []
      const flags = Object.entries(vars).flatMap(([key, value]) => ["--env", `${key}=${value}`])
      const lost = [
        ...Object.keys(entry ?? {}).filter((key) => !CLI_KEEPS[harness].has(key)),
        ...raw.filter(([, value]) => typeof value !== "string").map(([key]) => `env.${key}`),
      ]
      cliStep([[cli, "mcp", "add", ...(harness === "grok" ? ["--scope", "user"] : []), ...flags, SERVER, "--", ...argv]])
      if (lost.length) note(plan, harness, `mcp: ${harness} mcp add writes the entry anew and drops ${lost.join(", ")} from it; the backup keeps them`)
      if (harness === "grok" && existsSync(file) && /^\s*#/m.test(readFileSync(file, "utf8")))
        note(plan, harness, `mcp: grok mcp add rewrites ${file} without its comments; the backup keeps them`)
      return
    }
    case "opencode":
    case "muse":
    case "kimi": {
      const key = harness === "opencode" ? "mcp" : "mcpServers"
      const fresh: Json =
        harness === "opencode"
          ? { type: "local", command: argv, enabled: true, ...withVars }
          : harness === "kimi"
            ? { command: argv[0], args: argv.slice(1), deferred: false, ...withVars }
            : { type: "stdio", command: argv[0], args: argv.slice(1), mode: "optional", ...withVars }
      const type = entry && LOCAL_TYPE[harness] && entry.type !== LOCAL_TYPE[harness] ? { type: LOCAL_TYPE[harness] } : {}
      const changed: Json =
        harness === "opencode"
          ? { ...type, command: argv, enabled: true, ...withVars }
          : { ...type, command: argv[0], args: argv.slice(1), ...(entry && "enabled" in entry ? { enabled: true } : {}), ...withVars }
      let value = fresh
      let edit: ReturnType<typeof jsonEdit>
      try {
        edit = jsonEdit(
          file,
          (config) => {
            if (harness === "muse" && config.mcp_servers !== undefined)
              throw new Error("it has a mcp_servers key, and Muse drops every MCP server when both mcp_servers and mcpServers exist; merge them by hand first")
            const table = config[key] ?? {}
            if (!isObject(table)) throw new Error(`its ${key} key is not an object`)
            const existing = table[SERVER]
            value = isObject(existing) ? { ...withoutRemote(existing), ...changed } : fresh
            const base =
              Object.keys(config).length || harness === "kimi"
                ? config
                : harness === "opencode"
                  ? { $schema: "https://opencode.ai/config.json" }
                  : { schema_version: 1 }
            return { ...base, [key]: { ...table, [SERVER]: value } }
          },
          now,
        )
      } catch (error) {
        problem(plan, harness, `mcp: skipped, ${file}: ${message(error)}`)
        return
      }
      if (!edit) return
      const detail = entry
        ? `${Object.entries(changed)
            .map(([name, inner]) => `${key}.${SERVER}.${name} = ${JSON.stringify((redacted({ [name]: inner }) as Json)[name])}`)
            .join(", ")} (its other keys kept${dropped.length ? `, and ${dropped.join(", ")} dropped` : ""})`
        : `${key}.${SERVER} = ${JSON.stringify(redacted(value))}`
      addStep(plan, { harness, label: "mcp", file, plan: [`${verb} in ${file}`, detail], ...fileInstall(item, undefined, edit.apply) })
    }
  }
}

/** the manifest with `rules` as what setup owns in `item.file`; the item goes when it owns none */
const owning = (item: Added, rules: string[]) => (list: Added[]) => (rules.length ? remember({ ...item, rules })(list) : forget(item)(list))

type AgyMode = "write" | "prune" | "undo"

/** Split one validated JSON object or array at its own commas, keeping the closing whitespace outside the edit. */
function jsonParts(text: string) {
  const start = text.search(/[[{]/) + 1
  const body = text.slice(start, text.trimEnd().length - 1).trimEnd()
  const entries: string[] = []
  let from = 0
  let depth = 0
  for (const { 0: token, index } of body.matchAll(/"(?:\\.|[^"\\])*"|[{}[\],]/g)) {
    if (token === "[" || token === "{") depth++
    if (token === "]" || token === "}") depth--
    if (token === "," && depth === 0) {
      entries.push(body.slice(from, index))
      from = index + 1
    }
  }
  if (body) entries.push(body.slice(from))
  return { entries, render: (next: string[]) => text.slice(0, start) + next.join(",") + text.slice(start + body.length) }
}

function fieldPrefix(entry: string, key: string) {
  const match = /^\s*("(?:\\.|[^"\\])*")\s*:\s*/.exec(entry)!
  return JSON.parse(match[1]!) === key ? match[0] : undefined
}

function uniqueField(text: string, key: string): string {
  let found: string | undefined
  for (const entry of jsonParts(text).entries) {
    const prefix = fieldPrefix(entry, key)
    if (!prefix) continue
    if (found !== undefined) throw new Error(`it repeats the ${key} key, which agy may read differently`)
    found = entry.slice(prefix.length).trimEnd()
  }
  if (found === undefined) throw new Error("it is not valid JSON")
  return found
}

function editField(text: string, key: string, edit: (value: string | undefined) => string | undefined): string {
  const { entries, render } = jsonParts(text)
  for (const [i, entry] of entries.entries()) {
    const prefix = fieldPrefix(entry, key)
    if (!prefix) continue
    const end = entry.trimEnd().length
    const value = entry.slice(prefix.length, end)
    const next = edit(value === "null" ? undefined : value)
    if (next === undefined) entries.splice(i, 1)
    else entries[i] = prefix + next + entry.slice(end)
    return render(entries)
  }
  const next = edit(undefined)
  if (next !== undefined) entries.push(`"${key}":${next}`)
  return render(entries)
}

function agyEdit(item: Added, record: Added | undefined, mode: AgyMode) {
  const { text, config, permissions, allow } = agySettings(item.file)
  const ours = record?.rules ?? []
  const wanted = mode === "undo" ? [] : agyRules()
  const retained = new Map<string, number>()
  if (Array.isArray(record?.retained)) for (const rule of record.retained) retained.set(rule, (retained.get(rule) ?? 0) + 1)
  const copies = new Map<string, number>()
  for (const rule of allow) if (typeof rule === "string") copies.set(rule, (copies.get(rule) ?? 0) + 1)
  // Only literal relay tools could have been written by setup. Additional copies belong to the user.
  const held = ours.filter((rule) => {
    const left = copies.get(rule) ?? 0
    if (left <= (retained.get(rule) ?? 0) || !TOOLS.some(({ name }) => rule === `mcp(${SERVER}/${name})`)) return false
    copies.set(rule, left - 1)
    return true
  })
  const removed: string[] = []
  const keep = allow.map((rule) => {
    if (typeof rule !== "string" || wanted.includes(rule)) return true
    const left = copies.get(rule) ?? 0
    if (left > 0) {
      copies.set(rule, left - 1)
      return true
    }
    removed.push(rule)
    return false
  })
  const added = mode === "write" ? wanted.filter((rule) => !allow.includes(rule)) : []
  const next = [...allow.filter((_, i) => keep[i]), ...added]
  const owned = [...held.filter((rule) => wanted.includes(rule)), ...added]
  const kept = mode === "undo" ? next.filter((rule) => typeof rule === "string" && agyRules().includes(rule)).length : 0
  let created = held.length || !allow.length ? record?.created : undefined
  if (created && !["file", "permissions", "permissions:null", "allow", "allow:null"].includes(created)) created = undefined
  if (text === undefined) created = "file"
  else if (config.permissions === undefined) created = "permissions"
  else if (config.permissions === null) created = "permissions:null"
  else if (permissions.allow === undefined) created = "allow"
  else if (permissions.allow === null) created = "allow:null"
  const tracked: Added = created ? { ...item, created } : item
  const blank = config.permissions === undefined ? text : record?.blank
  if (created === "permissions" && typeof blank === "string" && !blank.trim()) tracked.blank = blank
  const cleanup = mode === "undo" && created && Array.isArray(permissions.allow) && !allow.length
  const empty = !next.length && (removed.length > 0 || cleanup)
  const removeFile = empty && created === "file" && text === `{"permissions":{"allow":${JSON.stringify(allow)}}}\n`
  const keepFile = mode === "undo" && text !== undefined && record?.created === "file" && !removeFile && !owned.length
  const duplicates = next.filter((rule): rule is string => typeof rule === "string" && removed.includes(rule))
  const pending = duplicates.length ? { ...tracked, retained: duplicates } : tracked
  let content: string | undefined
  if (removed.length || added.length || cleanup) {
    content = editField(text?.trim() ? text : "{}\n", "permissions", (object) => {
      if (empty && created && created !== "allow" && created !== "allow:null" && Object.keys(permissions).length === 1)
        return created === "permissions:null" ? "null" : undefined
      return editField(object ?? "{}", "allow", (array) => {
        if (empty && created) return created === "allow:null" ? "null" : undefined
        const { entries, render } = jsonParts(array ?? "[]")
        return render([...entries.filter((_, i) => keep[i]), ...added.map((rule) => JSON.stringify(rule))])
      })
    })
    if (empty && tracked.blank !== undefined && content === "{}\n") content = tracked.blank
  }
  return {
    content,
    removeFile,
    keepFile,
    removed,
    added,
    gone: ours.length - held.length,
    stray: strayAgyRules(next),
    kept,
    before: added.length || duplicates.length ? owning(pending, [...held, ...added]) : undefined,
    after: owning(tracked, owned),
  }
}

const deferredAgyRules = (plan: Plan) => (plan.fromUp ? plan.agyRemovals : undefined)

export function planAgyRules(plan: Plan, ctx: Pick<Ctx, "env" | "now" | "added">, mode: AgyMode) {
  const file = agySettingsFile(ctx.env)
  const item: Added = { harness: "agy", kind: "rules", file }
  const recorded = (list: Added[]) => list.find((other) => sameItem(other, item))
  if (mode === "prune" && !ctx.added.some((other) => sameItem(other, item)) && !existsSync(file)) return
  // a harness setup did not find is no reason to fail
  const report = mode === "prune" ? note : problem
  const blocked = linkProblem(file, false)
  if (blocked) {
    report(plan, "agy", `permissions: skipped, ${blocked}`)
    return
  }
  let planned: ReturnType<typeof agyEdit>
  try {
    planned = agyEdit(item, recorded(ctx.added), mode)
  } catch (error) {
    const issue = `permissions: ${unreadableAgy(file, error)}`
    if (mode === "prune") note(plan, "agy", `! ${issue}`)
    else problem(plan, "agy", issue)
    return
  }
  const { content, removed, added, gone, stray, kept } = planned
  if (mode !== "undo" && removed.length) {
    plan.agyRemovals = removed
    if (!plan.fromUp) for (const rule of removed) note(plan, "agy", `! permissions: will remove ${rule} from ${file}`)
  }
  if (planned.keepFile) note(plan, "agy", `permissions: keeps ${file} because it changed after setup created it`)
  if (kept) note(plan, "agy", `permissions: keeps ${kept} relay tool rule${kept === 1 ? "" : "s"} in ${file} that setup did not add`)
  const spawn = spawnRules(stray)
  const extra = stray.filter((rule) => !spawn.includes(rule))
  if (extra.length) note(plan, "agy", `permissions: keeps ${extra.join(" ")} in ${file}`)
  if (spawn.length)
    warn(plan, "agy", `permissions: ${file} allows ${spawnWarning(spawn, ", which setup has no record of adding: remove what you did not add yourself")}`)
  if (deferredAgyRules(plan)) return
  if (content === undefined && mode === "write") note(plan, "agy", `permissions: ${agyRules().length} relay tool rules already in ${file}`)
  if (content === undefined && !gone) return
  const remove = `remove ${removed.length} permissions.allow rule${removed.length === 1 ? "" : "s"}${added.length ? "" : ` from ${file}`}`
  let manifest = planned.after
  addStep(plan, {
    harness: "agy",
    label: "permissions",
    file,
    plan:
      content === undefined
        ? [`forget ${gone} rules setup added to ${file} that are gone`]
        : [
            ...(!added.length && !removed.length ? [`remove the empty permissions.allow setup created in ${file}`] : []),
            ...(added.length ? [`add ${added.length} permissions.allow rules to ${file} (headless agy denies MCP tools without them)`, added.join(" ")] : []),
            ...(removed.length ? (mode === "undo" ? [remove, removed.join(" ")] : [`${remove} that setup added and no longer writes`]) : []),
          ],
    apply: () => {
      const applied = agyEdit(item, recorded(readManifest(ctx.env)), mode)
      if (mode !== "undo" && (applied.removed.length !== removed.length || applied.removed.some((rule, i) => rule !== removed[i])))
        throw new Error(`the agy rules to remove changed after planning. Rerun ${CLI_NAME} setup`)
      manifest = applied.after
      if (applied.content === undefined) return undefined
      // Until the settings rename succeeds, the manifest must cover both additions and removals.
      if (applied.before) writeManifest(ctx.env, ctx.now, applied.before)
      if (applied.removeFile) return removeWithBackup(resolved(file), ctx.now)
      return writeFile(file, applied.content, ctx.now)
    },
    manifest: (list) => manifest(list),
  })
}

/** the command starts of hooks of ours a launch may have written, with and without its native client */
export const launcherPrefixes = (launch: HookLaunch): string[] =>
  launch.launcher ? [launch.launcher, ...(launch.native ? [[launch.native, ...launch.launcher]] : [])].map((words) => words.map(shellQuote).join(" ")) : []

export function hookContent(kind: Hooked, existing: string | undefined, blockStop: boolean, launch: HookLaunch): string {
  const options = { blockStop, ...launch }
  if (kind === "opencode") return opencodePlugin(options)
  if (kind === "muse") return `${JSON.stringify(musePlugin(options), null, 2)}\n`
  if (kind === "kimi") return kimiHooksToml(existing, kimiHookRules(options), launcherPrefixes(launch)).text
  if (kind === "codex") return mergeCodexHooks(existing, hookEntries(kind, options), launcherPrefixes(launch)).content!
  const settings = existing === undefined ? {} : (JSON.parse(existing) as unknown)
  if (kind === "agy") {
    if (!isObject(settings)) throw new Error("not a JSON object")
    return `${JSON.stringify({ ...settings, [AGY_HOOK_SET]: agyHookSet(options) }, null, 2)}\n`
  }
  return `${JSON.stringify(mergeHooks(settings, hookEntries(kind, options), launcherPrefixes(launch)), null, 2)}\n`
}

/** what `hooks install --scope user --write` would write, or undefined when the file already has it */
function desiredHooks(kind: Hooked, target: string, blockStop: boolean, launch: HookLaunch): string | undefined {
  const file = resolved(target)
  const existing = existsSync(file) ? readFileSync(file, "utf8") : undefined
  const content = hookContent(kind, existing, blockStop, launch)
  return content === existing ? undefined : content
}

/** whether a hooks file holds stops while messages are unread */
function holdsStops(kind: Hooked, target: string, launch: HookLaunch): boolean {
  try {
    const file = resolved(target)
    if (!existsSync(file)) return false
    const text = readFileSync(file, "utf8")
    if (kind === "opencode") return text.includes("const BLOCK_STOP = true")
    if (kind === "kimi") return JSON.stringify(kimiHooks(text)).includes(` hook ${kind} ${BLOCK_STOP}`)
    const config = JSON.parse(text) as unknown
    if (!isObject(config)) return false
    if (kind === "muse") return JSON.stringify(config).includes(BLOCK_STOP)
    if (kind === "agy") return JSON.stringify(config[AGY_HOOK_SET] ?? null).includes(BLOCK_STOP)
    if (kind === "codex") return codexCommands(config.hooks, launcherPrefixes(launch)).some((command) => command.includes(` hook codex ${BLOCK_STOP}`))
    return JSON.stringify(config.hooks ?? null).includes(` hook ${kind} ${BLOCK_STOP}`)
  } catch {
    return false
  }
}

/** whether a hooks file already has hooks of ours, whatever their version */
function hasHooks(kind: Hooked, target: string, launch: HookLaunch): boolean {
  try {
    const file = resolved(target)
    if (!existsSync(file)) return false
    if (kind === "opencode" || kind === "muse") return true
    if (kind === "kimi") return kimiHooks(readFileSync(file, "utf8")).some((rule) => kimiOurs(rule, launcherPrefixes(launch)))
    if (kind === "codex") return codexCommands(readJson(file)?.hooks, launcherPrefixes(launch)).length > 0
    if (kind !== "agy") return hasOurHooks(file, launcherPrefixes(launch))
    return AGY_HOOK_SET in (readJson(file) ?? {})
  } catch {
    return false
  }
}

/** identifies plugin files that setup may remove */
const OPENCODE_MARK = "// scp:"

const sha256 = (text: string) => `sha256:${createHash("sha256").update(text).digest("hex")}`

/** Muse's record of the scp plugin, from its installed.json */
function museInstalled(env: Env): Json | undefined {
  try {
    const plugins = readJson(museInstalledFile(env))?.plugins
    const record = isObject(plugins) ? plugins[SERVER] : undefined
    return isObject(record) ? record : undefined
  } catch {
    return undefined
  }
}

const installedFrom = (record: Json | undefined) => (record && isObject(record.source) ? String(record.source.path) : undefined)

/** whether two paths name the same file, so Muse's canonical /private/tmp matches /tmp */
function samePath(a: string | undefined, b: string): boolean {
  if (a === undefined) return false
  if (a === b) return true
  try {
    return realpathSync(a) === realpathSync(b)
  } catch {
    return false
  }
}

/** whether Muse still holds some of the scp plugin's hooks for review: a headless muse exec runs none of those */
function museReviewNeeded(cli: string, run: (argv: string[]) => RunResult): boolean {
  try {
    const caps = (JSON.parse(run([cli, "plugins", "inspect", SERVER, "--json"]).output) as Json).runtime_capabilities
    return Array.isArray(caps) && caps.some((cap) => isObject(cap) && cap.status === "review_needed")
  } catch {
    return false
  }
}

function pluginDir(manifest: string): string {
  return dirname(dirname(manifest))
}

/** the launch the Claude Code and codex hooks of this setup run */
const ctxLaunch = (ctx: Ctx): HookLaunch => ({ ...(ctx.hookLaunch ? { launcher: ctx.hookLaunch } : {}), ...(ctx.native ? { native: ctx.native } : {}) })

function readCodexHooks(file: string, launch: HookLaunch, blockStop: boolean | undefined) {
  const target = resolved(file)
  const original = existsSync(target) ? readSettingsText(target) : undefined
  const entries = blockStop === undefined ? {} : hookEntries("codex", { ...launch, blockStop })
  return { target, ...mergeCodexHooks(original, entries, launcherPrefixes(launch)) }
}

function planCodexHooks(plan: Plan, file: string, ctx: Ctx, action: { blockStop: boolean; held: string } | { forget: NonNullable<Step["manifest"]> }) {
  const harness = "codex"
  const launch = ctxLaunch(ctx)
  const undo = "forget" in action
  try {
    const { target, original, content, lines, manual, review: notice } = readCodexHooks(file, launch, undo ? undefined : action.blockStop)
    const details: string[] = []
    for (const line of lines) {
      if (line.manual) warn(plan, harness, `hooks: ${file}: ${line.text}`)
      else details.push(line.text)
    }
    const edit = content !== original
    if (!edit && (!undo || manual)) {
      if (!undo && !manual) note(plan, harness, `hooks: up to date in ${file}${action.held}`)
      return
    }
    let head: string
    let manifest: Step["manifest"]
    if (undo) {
      if (edit) head = `remove the ${CLI_NAME} hooks from ${file}`
      else head = original === undefined ? `forget ${file}, which is gone` : `forget ${file}, which has no ${CLI_NAME} hooks left`
      if (!manual) manifest = action.forget
    } else {
      head = `merge the ${CLI_NAME} hooks into ${file}${action.held}`
      if (!hasHooks(harness, file, launch)) manifest = remember({ harness, kind: "hooks", file })
    }
    const review = notice.length && codexHookConfig(file).disabled ? [] : notice
    plan.codexReview = review.length > 0
    addStep(plan, {
      harness,
      label: "hooks",
      file,
      plan: [head, ...details, ...review],
      afterWrite: review.slice(0, 1),
      apply: () => {
        if (resolved(file) !== target || !codexHooksUnchanged(target, original)) throw new Error(`${file} changed after planning. Rerun ${CLI_NAME} setup`)
        return edit ? writeFile(file, content!, ctx.now, { mode: 0o644 }) : undefined
      },
      manifest,
    })
  } catch (error) {
    problem(plan, harness, `hooks: skipped, ${file} is unreadable (${message(error)})`)
  }
}

function planHooks(plan: Plan, harness: SetupHarness, ctx: Ctx) {
  const { env, cwd, now, run } = ctx
  let kind: Hooked
  if (harness === "grok") {
    if (ctx.found.has("claude")) {
      note(plan, harness, "hooks: Grok runs the Claude Code hooks from ~/.claude/settings.json and labels them grok")
      return
    }
    kind = "claude"
  } else if (HOOKED.has(harness)) kind = harness as Hooked
  else return
  const file = hooksTarget(kind, "user", env, cwd)
  const launch: HookLaunch = {
    ...((kind === "claude" || kind === "codex") && ctx.hookLaunch ? { launcher: ctx.hookLaunch } : {}),
    ...(ctx.native ? { native: ctx.native } : {}),
  }
  const had = holdsStops(kind, file, launch)
  const blockStop = ctx.blockStop || had
  plan.hooks.set(harness, { kind, file, blockStop, launch })
  if (kind === "claude" || kind === "codex") {
    const others =
      kind === "claude" ? [hooksTarget("claude", "local", env, cwd), hooksTarget("claude", "project", env, cwd)] : [hooksTarget("codex", "project", env, cwd)]
    for (const other of new Set(others))
      if (other !== file && hasHooks(kind, other, launch))
        note(plan, harness, `hooks: warning, ${other} already runs the ${CLI_NAME} hooks: in that project every event reports twice; remove them there`)
  }
  const blocked = linkProblem(file, false)
  if (blocked) {
    problem(plan, harness, `hooks: skipped, ${blocked}`)
    return
  }
  for (const client of goneClients(kind, resolved(file))) note(plan, harness, `hooks: ${goneClientLine(client)}`)
  const held = had && !ctx.blockStop ? ` (it keeps ${BLOCK_STOP}, which the file has)` : ctx.blockStop && !had ? `, with ${BLOCK_STOP}` : ""
  if (kind === "codex") return planCodexHooks(plan, file, ctx, { blockStop, held })
  let content: string | undefined
  try {
    content = desiredHooks(kind, file, blockStop, launch)
  } catch (error) {
    problem(plan, harness, `hooks: skipped, ${file} is unreadable (${message(error)})`)
    return
  }
  const item = installItem(ctx, { harness, kind: "hooks", file }, hasHooks(kind, file, ctxLaunch(ctx)))
  if (kind === "muse") {
    const dir = pluginDir(file)
    const record = museInstalled(env)
    const from = installedFrom(record)
    const current = content ?? readFileSync(resolved(file), "utf8")
    const disabled = record?.enabled === false
    const install = content !== undefined || !samePath(from, dir) || record?.manifest_sha256 !== sha256(current)
    const cli = ctx.found.get("muse")!
    const review = install || museReviewNeeded(cli, run)
    if (!install && !disabled && !review) {
      note(plan, harness, `hooks: up to date in ${file}${held}`)
      return
    }
    const commands = [
      ...(install ? [[cli, "plugins", "install", dir, "--scope", "user"]] : []),
      ...(disabled ? [[cli, "plugins", "enable", SERVER]] : []),
      ...(review ? [[cli, "plugins", "approve", SERVER]] : []),
    ]
    const head = install
      ? `${content ? "write" : "install"} the ${CLI_NAME} plugin ${file}${held}${from && !samePath(from, dir) ? `, replacing the scp plugin installed from ${from}` : ""}${disabled ? ", and enable it, which Muse has disabled" : ""}`
      : disabled
        ? `enable the ${CLI_NAME} plugin ${file}, which Muse has disabled`
        : `approve the hooks of the ${CLI_NAME} plugin ${file}, which Muse holds for review`
    addStep(plan, {
      harness,
      label: "hooks",
      file,
      plan: [head, ...commands.map(shown), ...(review ? ["approves its hooks: a headless muse exec runs no hook Muse holds for review"] : [])],
      apply: () => {
        const next = install ? desiredHooks(kind, file, blockStop, launch) : undefined
        const saved = next === undefined ? undefined : writeFile(file, next, now, { mode: 0o644 })
        for (const argv of commands) {
          const result = run(argv)
          if (result.code !== 0) throw new Error(`muse plugins ${argv[2]} exited ${result.code}: ${lastLine(result.output)}`)
        }
        return saved
      },
      manifest: item && remember(item),
      landed: () => (existsSync(resolved(file)) ? "the plugin it wrote" : undefined),
    })
    return
  }
  if (!content) {
    note(plan, harness, `hooks: up to date in ${file}${held}`)
    return
  }
  const what = kind === "opencode" ? `write the ${CLI_NAME} plugin ${file}` : `merge the ${CLI_NAME} hooks into ${file}`
  const why = harness === "grok" ? " (Grok runs the Claude Code hooks; claude is not installed)" : ""
  addStep(plan, {
    harness,
    label: "hooks",
    file,
    plan: [`${what}${why}${held}`],
    ...fileInstall(item, launch, () => {
      const next = desiredHooks(kind, file, blockStop, launch)
      return next === undefined ? undefined : writeFile(file, next, now, { mode: 0o644 })
    }),
  })
}

function planUnhooks(plan: Plan, harness: SetupHarness, ctx: Ctx) {
  const kind: Hooked | undefined = harness === "grok" ? "claude" : HOOKED.has(harness) ? (harness as Hooked) : undefined
  if (!kind) return
  const file = hooksTarget(kind, "user", ctx.env, ctx.cwd)
  const items = ctx.added.filter(
    (item) => item.kind === "hooks" && (kind === "claude" ? item.harness === "claude" || item.harness === "grok" : item.harness === harness),
  )
  if (harness === "grok" && items.length) {
    if (ctx.wanted.includes("claude")) return
    if (ctx.found.has("claude")) {
      note(plan, harness, `hooks: keeps the hooks in ${file}, which Claude Code runs too; undo them with --harness claude`)
      return
    }
  }
  if (!items.length) {
    if (harness !== "grok" && hasHooks(kind, file, ctxLaunch(ctx))) note(plan, harness, `hooks: keeps the hooks in ${file}, which setup did not add`)
    return
  }
  for (const path of new Set(items.map((item) => item.file)))
    planUnhook(
      plan,
      harness,
      kind,
      path,
      items.filter((item) => item.file === path),
      ctx,
    )
}

function planUnhook(plan: Plan, harness: SetupHarness, kind: Hooked, file: string, items: Added[], ctx: Ctx) {
  const { now, run } = ctx
  let target: string
  try {
    target = resolved(file)
  } catch (error) {
    problem(plan, harness, `hooks: skipped, ${message(error)}`)
    return
  }
  const forgotten = (added: Added[]) => added.filter((other) => !items.some((item) => sameItem(item, other)))
  if (kind === "codex") return planCodexHooks(plan, file, ctx, { forget: forgotten })
  const gone: Step = { harness, label: "hooks", file, plan: [`forget ${file}, which is gone`], apply: () => undefined, manifest: forgotten }
  if (kind === "muse") {
    const cli = ctx.found.get("muse")
    const installed = samePath(installedFrom(museInstalled(ctx.env)), pluginDir(file))
    if (!existsSync(target) && !installed) {
      addStep(plan, gone)
      return
    }
    if (installed && !cli) {
      problem(plan, harness, "hooks: Muse still has the scp plugin, and muse is not installed to remove it")
      return
    }
    const remove = installed ? [cli!, "plugins", "remove", SERVER] : undefined
    addStep(plan, {
      harness,
      label: "hooks",
      file,
      plan: [`remove the ${CLI_NAME} plugin ${file}`, ...(remove ? [shown(remove)] : [])],
      apply: () => {
        if (remove) {
          const result = run(remove)
          if (result.code !== 0) throw new Error(`muse plugins remove exited ${result.code}: ${lastLine(result.output)}`)
        }
        if (!existsSync(target)) return undefined
        const saved = backup(target, now)
        unlinkSync(target)
        return saved
      },
      manifest: forgotten,
    })
    return
  }
  if (!existsSync(target)) {
    addStep(plan, gone)
    return
  }
  if (kind === "opencode") {
    const text = readFileSync(target, "utf8")
    if (!text.startsWith(OPENCODE_MARK) || !/^const BLOCK_STOP = (true|false)$/m.test(text)) {
      note(plan, harness, `hooks: ${file} is not a ${CLI_NAME} plugin any more; left in place`)
      return
    }
    addStep(plan, {
      harness,
      label: "hooks",
      file,
      plan: [`remove the plugin file ${file}`],
      apply: () => removeWithBackup(target, now),
      manifest: forgotten,
    })
    return
  }
  if (kind === "kimi") {
    const created = items.some((item) => item.created === "file")
    const cut = () => kimiHooksToml(readFileSync(target, "utf8"), [], launcherPrefixes(ctxLaunch(ctx)))
    let planned: ReturnType<typeof cut>
    try {
      planned = cut()
    } catch (error) {
      problem(plan, harness, `hooks: skipped, ${file} is unreadable (${message(error)})`)
      return
    }
    const remove = created && !planned.text.trim()
    if (!planned.removed && !remove) {
      addStep(plan, { ...gone, plan: [`forget ${file}, which has no ${CLI_NAME} hooks left`] })
      return
    }
    addStep(plan, {
      harness,
      label: "hooks",
      file,
      plan: [remove ? `remove the file setup created at ${file}` : `remove the ${CLI_NAME} hooks from ${file}`],
      apply: () => {
        const { text, removed } = cut()
        if (created && !text.trim()) return removeWithBackup(target, now)
        return removed ? writeFile(file, text, now) : undefined
      },
      manifest: forgotten,
    })
    return
  }
  let edit: ReturnType<typeof jsonEdit>
  try {
    edit = jsonEdit(
      file,
      (config) => {
        if (kind === "agy") {
          if (!(AGY_HOOK_SET in config)) return undefined
          const { [AGY_HOOK_SET]: _ours, ...rest } = config
          return rest
        }
        if (!isObject(config.hooks)) return undefined
        const merged = mergeHooks(config, {}, launcherPrefixes(ctxLaunch(ctx)))
        return JSON.stringify(merged.hooks) === JSON.stringify(config.hooks) ? undefined : merged
      },
      now,
    )
  } catch (error) {
    problem(plan, harness, `hooks: skipped, ${file} is unreadable (${message(error)})`)
    return
  }
  addStep(
    plan,
    edit
      ? { harness, label: "hooks", file, plan: [`remove the ${CLI_NAME} hooks from ${file}`], apply: edit.apply, manifest: forgotten }
      : { ...gone, plan: [`forget ${file}, which has no ${CLI_NAME} hooks left`] },
  )
}

function planUnmount(plan: Plan, harness: SetupHarness, ctx: Ctx) {
  const { now, run } = ctx
  const cli = ctx.found.get(harness)
  const item = ctx.added.find((other) => other.harness === harness && other.kind === "mcp")
  const file = item?.file ?? mcpFile(harness, ctx.env)
  let entry: Json | undefined
  try {
    entry = mountedEntry(harness, file)
  } catch (error) {
    problem(plan, harness, `mcp: skipped, ${file} is unreadable (${message(error)})`)
    return
  }
  if (!item) {
    if (entry) note(plan, harness, `mcp: keeps the ${SERVER} in ${file}, which setup did not add`)
    return
  }
  const created = harness === "kimi" && item.created === "file"
  const gone = () =>
    addStep(plan, { harness, label: "mcp", file, plan: [`forget ${SERVER} in ${file}, which is gone`], apply: () => undefined, manifest: forget(item) })
  if (!entry && !created) return gone()
  if (!FILE_MOUNTED.has(harness) && !cli) {
    problem(plan, harness, `mcp: ${file} still mounts ${SERVER}, and ${harness} is not installed to remove it; remove it by hand`)
    return
  }
  const command =
    harness === "claude" || harness === "grok"
      ? [cli!, "mcp", "remove", "--scope", "user", SERVER]
      : harness === "codex" || harness === "agy"
        ? [cli!, "mcp", "remove", SERVER]
        : undefined
  if (command) {
    addStep(plan, {
      harness,
      label: "mcp",
      file,
      plan: [`remove ${SERVER} from ${file}`, shown(command)],
      apply: () => runEditing(file, now, run, [command]),
      manifest: forget(item),
    })
    return
  }
  const key = harness === "opencode" ? "mcp" : "mcpServers"
  const empty = (config: Json) => Object.keys(config).length === 1 && isObject(config.mcpServers) && !Object.keys(config.mcpServers).length
  const edit = jsonEdit(
    file,
    (config) => {
      const servers = config[key]
      if (!isObject(servers) || !isObject(servers[SERVER])) return undefined
      const { [SERVER]: _ours, ...rest } = servers
      return { ...config, [key]: rest }
    },
    now,
    created ? empty : undefined,
  )
  if (!edit) return gone()
  const line = edit.remove ? `remove the file setup created at ${file}` : `remove ${key}.${SERVER} from ${file}`
  addStep(plan, { harness, label: "mcp", file, plan: [line], apply: edit.apply, manifest: forget(item) })
}

const LISTING: Partial<Record<SetupHarness, string[]>> = {
  claude: ["mcp", "get", SERVER],
  codex: ["mcp", "list"],
  opencode: ["mcp", "list"],
  grok: ["mcp", "list"],
  agy: ["mcp", "list"],
}

/**
 * Whether a harness's own MCP listing shows the mount (`want`, or its argv) or, without `want`, that it
 * is gone. Claude and OpenCode start the server and report it connected; Codex, Grok and agy only list it.
 */
export function verifyMount(
  harness: SetupHarness,
  cli: string,
  env: Env,
  run: (argv: string[]) => RunResult,
  want?: string[] | Mount,
): { ok: boolean; line: string } {
  const expected = Array.isArray(want) ? want : want?.argv
  const args = LISTING[harness]
  if (!args) {
    let entry: Json | undefined
    try {
      entry = mountedEntry(harness, mcpFile(harness, env))
    } catch {}
    const right = Boolean(entry) && (!want || entryRight(harness, entry!, want))
    const where = `in ${mcpFile(harness, env)} (${harness === "kimi" ? "Kimi" : "Muse"} has no MCP listing command)`
    if (!expected) return { ok: !entry, line: `${entry ? "still configured" : "removed"} ${where}` }
    return { ok: right, line: `${right ? "configured" : entry ? "failed: a different scp is configured" : "failed: missing"} ${where}` }
  }
  const command = `${basename(cli)} ${args.join(" ")}`
  const result = run([cli, ...args])
  const text = stripAnsi(result.output)
  const lines = text.split("\n").map((line) => line.trim())
  const named = new RegExp(`(^|\\s)${SERVER}(:|\\s|$)`)
  const listed = harness === "claude" ? result.code === 0 && text.includes(`${SERVER}:`) : lines.some((line) => named.test(line))
  if (!expected) {
    const gone = harness === "claude" ? new RegExp(`No MCP server named "${SERVER}"`).test(text) : result.code === 0 && !listed
    return {
      ok: gone,
      line: gone ? `removed (${command})` : listed ? `still listed by ${command}` : `unknown: ${command} exited ${result.code}: ${lastLine(result.output)}`,
    }
  }
  if (!listed && result.timedOut) {
    const file = mcpFile(harness, env)
    let entry: Json | undefined
    try {
      entry = mountedEntry(harness, file)
    } catch {}
    const path = tilde(file, env)
    const detail = entry && entryRight(harness, entry, want!) ? `written in ${path}, check it later with: ${command}` : `not in ${path}`
    return {
      ok: false,
      line: `failed: ${command} did not answer within ${VERIFY_TIMEOUT_MS / 1000} s, so setup could not confirm the entry; ${SERVER} is ${detail}`,
    }
  }
  if (!listed)
    return { ok: false, line: `failed: ${command} does not list ${SERVER}${result.code ? ` (exit ${result.code}: ${lastLine(result.output)})` : ""}` }
  if (harness === "claude") {
    const field = (name: string) =>
      lines
        .find((line) => line.startsWith(`${name}:`))
        ?.slice(name.length + 1)
        .trim()
    const runs = [field("Command"), field("Args")].filter(Boolean).join(" ")
    if (runs !== expected.join(" ")) return { ok: false, line: `failed (${command}: it runs ${runs || "an unlisted command"}, not ${expected.join(" ")})` }
  }
  if (harness === "opencode") {
    const file = mcpFile(harness, env)
    let entry: Json | undefined
    try {
      entry = mountedEntry(harness, file)
    } catch {}
    if (!entry || !entryRight(harness, entry, want!))
      return { ok: false, line: `failed: the ${SERVER} in ${file} is not this local one (${command} lists a ${SERVER})` }
  }
  if (harness === "claude" || harness === "opencode") {
    const status = harness === "claude" ? lines.find((line) => line.startsWith("Status:")) : lines.find((line) => named.test(line))
    const connected = /[✔✓]/.test(status ?? "") && /\bconnected\b/i.test(status ?? "") && !/disconnected|fail/i.test(status ?? "")
    return { ok: connected, line: `${connected ? "mounted" : "failed"} (${command}: ${status ?? "no status"})` }
  }
  const line = lines.find((entry) => named.test(entry))!
  const flat = line.replace(/\s+/g, " ")
  const right = ` ${flat} `.includes(` ${expected.join(" ")} `) && !/\bdisabled\b/i.test(flat)
  return { ok: right, line: right ? `configured (${command} lists it; ${basename(cli)} does not start servers to check them)` : `failed (${command}: ${line})` }
}

/** whether `muse plugins list --json` shows the scp plugin from `dir` at `manifest`'s hash; without `manifest`, that it is gone */
export function verifyMusePlugin(cli: string, dir: string, run: (argv: string[]) => RunResult, manifest?: string): { ok: boolean; line: string } {
  const result = run([cli, "plugins", "list", "--json"])
  let record: Json | undefined
  try {
    const plugins = (JSON.parse(result.output) as Json).plugins
    const found = Array.isArray(plugins) ? plugins.find((plugin) => isObject(plugin) && isObject(plugin.record) && plugin.record.id === SERVER) : undefined
    record = isObject(found) && isObject(found.record) ? found.record : undefined
  } catch {
    return { ok: false, line: `unknown: muse plugins list --json exited ${result.code}: ${lastLine(result.output)}` }
  }
  const ours = samePath(installedFrom(record), dir)
  if (manifest === undefined) return { ok: !ours, line: ours ? "still installed (muse plugins list)" : "removed (muse plugins list)" }
  if (!ours) return { ok: false, line: "failed: muse plugins list does not show the scp plugin from setup" }
  const current = record!.manifest_sha256 === sha256(manifest) && record!.enabled !== false
  return {
    ok: current,
    line: current ? "installed (muse plugins list)" : "failed: Muse has another version of the plugin, or it is disabled (muse plugins list)",
  }
}

type Settings = Pick<SetupOptions, "join" | "handles"> & { token?: boolean }

function prepareSettings(env: Env, { join, handles, token }: Settings, policyDir?: string) {
  const fresh = handles ? "existing" : initialHandles(env, token === true, [manifestFile(env), claudeVersionFile(env)], policyDir)
  if (join || handles) setSetupConfig(env, join, handles)
  return fresh
}

export function setupSettings(env: Env, options: Settings, out: (line: string) => void, policyDir?: string): void {
  applyFreshHandles(env, prepareSettings(env, options, policyDir), out)
}

/** `swarm setup`: the plan, and with `write` its application and a check per harness */
export function relaySetup(options: SetupOptions, deps: SetupDeps): number {
  const env = deps.env
  const engine = options.engine ?? env.SCP_ENGINE ?? "auto"
  if (!["auto", "ts", "native"].includes(engine)) throw new RelayUsage("--engine and SCP_ENGINE take auto, ts or native")
  const native = engine === "ts" || options.undo || options.hooks === false || options.cowork ? undefined : nativeHook(env, deps.version ?? "0.0.0")
  if (engine === "native" && !native && !options.undo && options.hooks !== false && !options.cowork)
    throw new RelayUsage("Native hook client missing, not executable, or version differs from CLI; install the matching native package or set SCP_HOOK_BIN")
  if (options.cowork) {
    if (
      options.undo ||
      options.harness !== undefined ||
      options.hooks !== undefined ||
      options.blockStop ||
      options.join !== undefined ||
      options.handles !== undefined
    )
      throw new RelayUsage("--cowork takes only --bin and optionally --write")
    return coworkSetup(options, { env, out: deps.out, version: deps.version ?? "0.0.0", which: deps.which ?? ((name) => whichOnPath(name, env)) })
  }
  const now = deps.now ?? new Date()
  const which = deps.which ?? ((name: string) => whichOnPath(name, env))
  const run = deps.run ?? ((argv, cwd) => runCommand(argv, env, cwd))
  const out = (line: string) => deps.out(tilde(line, env))
  if (options.harness !== undefined && !(SETUP_HARNESSES as readonly string[]).includes(options.harness)) {
    throw new RelayUsage(`--harness is one of ${SETUP_HARNESSES.join(", ")}`)
  }
  if (options.blockStop && (options.hooks === false || options.undo)) throw new RelayUsage(`${BLOCK_STOP} goes with the hooks: not with --no-hooks or --undo`)
  if (options.join !== undefined && options.undo) throw new RelayUsage("--join sets how sessions join: not with --undo")
  if (options.handles !== undefined && options.undo) throw new RelayUsage("--handles sets how sessions are named: not with --undo")
  let added: Added[]
  try {
    added = readManifest(env)
  } catch (error) {
    throw new RelayUsage(`${manifestFile(env)}, setup's list of what it added, is unreadable (${message(error)}); fix or remove it`)
  }
  const onPath = which(CLI_NAME)
  let bin: string
  if (options.bin !== undefined) {
    if (!isAbsolute(options.bin)) throw new RelayUsage(`--bin takes an absolute path to the ${CLI_NAME} binary`)
    if (!executable(options.bin)) throw new RelayUsage(`--bin ${options.bin} is not an executable file`)
    bin = options.bin
  } else if (onPath) bin = onPath
  else if (options.undo) bin = CLI_NAME
  else throw new RelayUsage(`${CLI_NAME} is not on PATH: pass --bin /absolute/path/to/${CLI_NAME} (the mounts then run that path)`)
  const found = detectHarnesses(env, which)
  const wanted = SETUP_HARNESSES.filter((harness) => options.harness === undefined || options.harness === harness)
  const detected = wanted.filter((harness) => found.has(harness))
  const missing = wanted.filter((harness) => !found.has(harness))
  const action = options.write ? "applying" : "dry run, nothing is written (add --write to apply)"
  out(`${CLI_NAME} setup${options.undo ? " --undo" : ""}: ${action}`)
  let hooks = options.hooks !== false
  let unresolved = 0
  const fresh = options.write && !options.undo && !options.fromUp ? prepareSettings(env, options, deps.policyDir) : "existing"
  if (options.handles) out(`handles: ${options.handles}${options.write ? "" : ", saved with --write"}`)
  if (options.join !== undefined) {
    out(
      `join: ${options.join}${options.join === "manual" ? ` (a session stays off the relay until it runs ${CLI_NAME} join <name>)` : " (every hooked session joins when it starts)"}${options.write ? "" : ", saved with --write"}`,
    )
  }
  if (options.hooks === false) out(`hooks: ${options.undo ? "kept (--no-hooks)" : "not installed (--no-hooks); only the MCP shim is mounted"}`)
  const mounts = launcher(bin, env, which)
  let nativeServer: string | undefined
  let hookLaunch: string[] | undefined = onPath ? launcher(onPath, env, which).argv : undefined
  if (!options.undo) {
    const how = mounts.node ? `, run by ${mounts.node} since it is a node script and a desktop app's PATH may have no node` : ""
    if (options.bin !== undefined) out(`mounts run: ${mounts.argv.map(shellWord).join(" ")} (from --bin${how}; they break if that file moves)`)
    else {
      const target = resolved(bin)
      out(
        `mounts run: ${mounts.argv.map(shellWord).join(" ")} (${CLI_NAME} on PATH, by ${mounts.node ? "its real path" : `that path${target !== bin ? ` and not its target ${target}` : ""}`}${how}, so a harness started without your PATH finds it)`,
      )
    }
    if (mounts.problem) out(`! ${mounts.problem}: a harness started without your PATH may not start the mount`)
    const mode = nativeMode(env)
    if (mode !== "off") {
      const version = deps.version ?? "0.0.0"
      const broker = mode === "all" ? "the native broker" : "the TypeScript broker"
      const given = nativeAsked(env) ? `SCP_NATIVE=${env.SCP_NATIVE}` : "the default, SCP_NATIVE=0 opts out"
      nativeServer = nativeSwarm(env, version)
      if (nativeServer)
        out(
          `native MCP: the mounts run ${nativeServer} mcp directly (${given}, version ${version}), told to start ${CLI_NAME} as above and ${broker}; rerun setup after an upgrade that moves it`,
        )
      else if (nativeAsked(env))
        out(
          `! SCP_NATIVE=${env.SCP_NATIVE} but no native swarm ${version} (install the native package for this platform or set SCP_SWARM_BIN): the mounts run ${CLI_NAME} mcp through node`,
        )
    }
    const help = run([...mounts.argv, "help", "--all"]).output
    if (!help.includes(`${CLI_NAME} mcp`)) {
      out(`! ${bin} has no \`${CLI_NAME} mcp\` (its \`help --all\` does not list it): update it, or pass --bin with a ${CLI_NAME} that has the relay`)
      if (options.write) return 1
    }
    applyFreshHandles(env, fresh, out)
    if (hooks && env.SCP_TRANSPORT === "cloud") {
      out(
        `! the hooks report to the local broker, and SCP_TRANSPORT=cloud bypasses it: hooks are skipped; link the broker instead (${CLI_NAME} cloud enable), unset it and rerun`,
      )
      hooks = false
      unresolved++
    } else if (hooks && !onPath) {
      out(`! the hooks run \`${CLI_NAME} hook\` from PATH, where there is no ${CLI_NAME}: hooks are skipped until it is there`)
      hooks = false
      unresolved++
    } else if (hooks && !(options.bin === undefined ? help : run([onPath!, "help", "--all"]).output).includes(`${CLI_NAME} hook`)) {
      out(`! the hooks run \`${CLI_NAME} hook\` from PATH, and ${onPath} has no \`${CLI_NAME} hook\`: hooks are skipped until it does`)
      hooks = false
      unresolved++
    } else if (hooks) {
      hookLaunch = launcher(onPath!, env, which).argv
      if (native)
        out(`native hooks: ${native} (version ${deps.version ?? "0.0.0"}) runs each hook, and a hook runs the command below without it once that file is gone`)
      out(
        `hooks run: ${hookLaunch.map(shellWord).join(" ")} for claude and codex, whose desktop apps start them without your PATH; ${CLI_NAME} from each harness's PATH for the others (${onPath} here${options.bin !== undefined ? ", not --bin" : ""})`,
      )
    }
  }
  out(`found: ${detected.map((harness) => `${harness} (${found.get(harness)})`).join(", ") || "none"}`)
  if (missing.length) out(`not installed: ${missing.join(", ")}`)
  const t3 = options.undo ? undefined : (deps.t3 ?? (() => detectT3(env, which)))()
  if (t3)
    out(
      `T3 Code (${t3}): its codex and Claude Code sessions use those harnesses' mounts and hooks below, so it needs no setup of its own; ${CLI_NAME} t3code --thread <id> wakes a thread`,
    )

  const plan: Plan = { fromUp: options.fromUp === true, steps: [], lines: [], problems: 0, warnings: new Set(), hooks: new Map() }
  const selected = detected.filter((harness) => {
    const skip = options.undo ? undefined : setupSkip(harness, env)
    if (skip) note(plan, harness, skip)
    return !skip
  })
  const ctx: Ctx = {
    env,
    cwd: deps.cwd,
    now,
    run,
    found,
    added,
    wanted,
    blockStop: options.blockStop === true,
    ...(native ? { native } : {}),
    ...(hookLaunch ? { hookLaunch } : {}),
  }
  for (const harness of options.undo ? wanted : selected) {
    if (options.undo) planUnmount(plan, harness, ctx)
    else planMount(plan, harness, setupMount(harness, mounts.argv, nativeServer, env), ctx)
    if (harness === "agy") planAgyRules(plan, ctx, options.undo ? "undo" : "write")
    if (hooks) (options.undo ? planUnhooks : planHooks)(plan, harness, ctx)
  }
  // $SCP_AGY_BIN can still run an agy this PATH does not find
  if (!options.undo && wanted.includes("agy") && !found.has("agy")) planAgyRules(plan, ctx, "prune")
  for (const harness of wanted) {
    const mine = plan.lines.filter((line) => line.harness === harness)
    if (!found.has(harness) && !mine.length) continue
    out("")
    out(`${harness}${found.has(harness) ? "" : " (not installed)"}:`)
    for (const { text, step } of mine) {
      if (text) out(`  ${text}`)
      if (!step) continue
      const [head, ...rest] = step.plan
      out(`  ${step.label}: ${head}`)
      for (const line of rest) deps.out(`      ${line}`)
    }
    const target = plan.hooks.get(harness)
    if (!options.write && harness === "codex" && target && which("codex")) deps.checkCodex?.(found.get(harness)!, target, !!plan.codexReview)
    if (options.undo && !mine.length) out("  nothing setup added")
  }
  unresolved += plan.problems
  out("")
  const deferred = deferredAgyRules(plan)
  if (deferred) {
    const err = deps.err ?? ((line: string) => process.stderr.write(`${line}\n`))
    const file = tilde(agySettingsFile(env), env)
    err(`${CLI_NAME} up: agy settings ${file} still allow ${deferred.join(", ")}. Run ${CLI_NAME} setup --write to remove the listed rules.`)
  }
  if (!plan.steps.length)
    out(
      options.undo
        ? "nothing to remove"
        : deferred
          ? "no other changes planned"
          : plan.warnings.has("codex")
            ? "nothing to change automatically. Review the items marked !"
            : plan.warnings.size
              ? "nothing to change; the rules marked ! stay until you remove them"
              : !selected.length && detected.length
                ? "no changes planned"
                : "everything is in place; nothing to do",
    )
  else if (!options.write) out(`${plan.steps.length} change${plan.steps.length === 1 ? "" : "s"} planned; rerun with --write to apply`)
  if (unresolved) out(`${unresolved} item${unresolved === 1 ? "" : "s"} marked ! ${options.write ? "need" : "will need"} a fix by hand or a rerun`)
  if (!options.write) return 0

  let failures = unresolved
  const applied = new Set<Step>()
  for (const step of plan.steps) {
    try {
      const saved = step.apply()
      applied.add(step)
      if (step.harness === "agy" && step.label === "permissions")
        for (const rule of plan.agyRemovals ?? []) out(`  ! agy permissions: removed ${rule} from ${step.file}`)
      if (step.manifest) writeManifest(env, now, step.manifest)
      out(`${step.harness} ${step.label}: done${saved ? ` (backup ${saved})` : ""}`)
    } catch (error) {
      failures++
      let kept: string | undefined
      try {
        kept = step.manifest && step.landed?.()
        if (kept) writeManifest(env, now, step.manifest!)
      } catch {
        kept = undefined
      }
      out(`${step.harness} ${step.label}: FAILED, ${message(error)}${kept ? `; ${kept} is recorded, so --undo removes it` : ""}`)
    }
    if (applied.has(step)) for (const line of step.afterWrite ?? []) out(line)
  }
  out("")
  out("verify:")
  const check = (ok: boolean, line: string) => {
    if (!ok) failures++
    out(`  ${line}`)
  }
  const scratch = mkdtempSync(join(tmpdir(), "scp-setup-"))
  const neutral = join(scratch, "relay-setup-check")
  mkdirSync(neutral)
  const runNeutral = (argv: string[]) => (deps.run ? deps.run(argv, neutral) : runCommand(argv, env, neutral, deps.verifyTimeoutMs))
  let allow: string[] = []
  if (!deferred && wanted.includes("agy")) {
    try {
      allow = agyAllow(agySettingsFile(env))
    } catch {}
  }
  try {
    for (const harness of selected) {
      const cli = found.get(harness)!
      if (options.undo) {
        if (plan.steps.some((step) => step.harness === harness && step.label === "mcp" && applied.has(step))) {
          const result = verifyMount(harness, cli, env, runNeutral)
          check(result.ok, `${harness}: ${result.line}`)
        }
        const plugin = plan.steps.find((step) => step.harness === harness && harness === "muse" && step.label === "hooks" && applied.has(step))
        if (plugin) {
          const result = verifyMusePlugin(cli, pluginDir(plugin.file), runNeutral)
          check(result.ok, `muse hooks: ${result.line}`)
        }
        continue
      }
      const result = verifyMount(harness, cli, env, runNeutral, setupMount(harness, mounts.argv, nativeServer, env))
      check(result.ok, `${harness}: ${result.line}`)
      if (harness === "agy" && !deferred) {
        const present = agyRules().filter((rule) => allow.includes(rule)).length
        check(present === agyRules().length, `agy permissions: ${present} of ${agyRules().length} relay tool rules in ${agySettingsFile(env)}`)
      }
      const target = plan.hooks.get(harness)
      if (!target) continue
      let inPlace = false
      let needsReview = false
      try {
        if (target.kind === "codex") {
          const { original, content, manual } = readCodexHooks(target.file, target.launch, target.blockStop)
          needsReview = manual
          inPlace = !manual && original === content
        } else inPlace = desiredHooks(target.kind, target.file, target.blockStop, target.launch) === undefined
      } catch {}
      check(inPlace, `${harness} hooks: ${inPlace ? "in place" : needsReview ? "needs review" : "missing"} in ${target.file}`)
      if (harness === "codex" && (which("codex") || codexHookConfig(target.file).disabled)) deps.checkCodex?.(cli, target, !!plan.codexReview)
      if (harness === "claude" && inPlace) cacheClaudeVersion(cli, env, runNeutral)
      if (target.kind === "muse" && inPlace) {
        const plugin = verifyMusePlugin(cli, pluginDir(target.file), runNeutral, readFileSync(resolved(target.file), "utf8"))
        check(plugin.ok, `muse hooks: ${plugin.line}`)
      }
    }
  } finally {
    rmSync(scratch, { recursive: true, force: true })
  }
  const spawn = spawnRules(allow)
  if (spawn.length) out(`  ! agy permissions: ${agySettingsFile(env)} still allows ${spawnWarning(spawn)}`)
  if (plan.steps.some((step) => step.label === "hooks" && applied.has(step))) {
    out("")
    out("restart sessions started before setup: harnesses read hooks only at session start")
  }
  return failures ? 1 : 0
}

/** keeps `claude --version` where the hooks read it ({@link claudeVersionFile}), so a stop of an older Claude Code blocks; a failure keeps the last one */
export function cacheClaudeVersion(cli: string, env: Env, run: (argv: string[]) => RunResult): void {
  const result = run([cli, "--version"])
  const version = /\d+\.\d+\.\d+/.exec(result.output)?.[0]
  if (result.code !== 0 || !version) return
  try {
    const file = claudeVersionFile(env)
    mkdirSync(dirname(file), { recursive: true })
    writeFileSync(file, `${version}\n`)
  } catch {}
}

/** setup's own flags: --hooks, the default, is accepted and changes nothing */
export function parseSetupArgs(args: string[]): SetupOptions | "help" {
  const options = {
    cowork: { type: "boolean" },
    write: { type: "boolean" },
    undo: { type: "boolean" },
    hooks: { type: "boolean" },
    "no-hooks": { type: "boolean" },
    "block-stop-on-unread": { type: "boolean" },
    bin: { type: "string" },
    engine: { type: "string" },
    harness: { type: "string" },
    join: { type: "string" },
    handles: { type: "string" },
    help: { type: "boolean", short: "h" },
  } as const
  let parsed: ReturnType<typeof parseArgs<{ options: typeof options }>>
  try {
    parsed = parseArgs({
      args,
      options,
      allowPositionals: false,
      strict: true,
    })
  } catch (error) {
    throw new RelayUsage(message(error))
  }
  const { help, hooks, "no-hooks": noHooks, "block-stop-on-unread": blockStop, join: joins, handles, engine, ...rest } = parsed.values
  if (help) return "help"
  if (engine !== undefined && engine !== "auto" && engine !== "ts" && engine !== "native") throw new RelayUsage("--engine takes auto, ts or native")
  if (joins !== undefined && joins !== "auto" && joins !== "manual") throw new RelayUsage("--join takes auto or manual")
  if (handles !== undefined && handles !== "code" && handles !== "folder") throw new RelayUsage("--handles takes code or folder")
  if (hooks && noHooks) throw new RelayUsage("--hooks and --no-hooks contradict each other; the hooks are installed unless --no-hooks")
  return {
    ...rest,
    ...(engine ? { engine } : {}),
    ...(noHooks ? { hooks: false } : {}),
    ...(blockStop ? { blockStop } : {}),
    ...(handles !== undefined ? { handles } : {}),
    ...(joins !== undefined ? { join: joins as JoinMode } : {}),
  }
}

/** parses setup flags before the shared command parser */
export async function relaySetupCommand(args: string[], cwd: string, out: (line: string) => void, version = "0.0.0"): Promise<number> {
  if (args[0] === "claude-desktop") {
    const desktop = parseClaudeDesktopArgs(args.slice(1))
    if (desktop === "help") {
      out(CLAUDE_DESKTOP_HELP)
      return 0
    }
    return claudeDesktopSetup(desktop, { env: process.env, out, version, which: (name) => whichOnPath(name, process.env) })
  }
  const options = parseSetupArgs(args)
  if (options === "help") {
    out(SETUP_HELP)
    return 0
  }
  return (await import("./codex-trust")).setupWithTrust(options, { env: process.env, cwd, out, version, policyDir: dirname(policyPath()) })
}
