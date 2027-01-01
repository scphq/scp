import { describe, expect, test } from "bun:test"
import { createHash } from "node:crypto"
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs"
import { basename, dirname, join } from "node:path"
import { spawnSync } from "node:child_process"
import { renameSync } from "node:fs"
import { TOOLS } from "@scp-dev/mcp"
import agyTools from "../../spec/schema/cli/agy-tools.json" with { type: "json" }
import { UP_SETUP } from "./up"
import { BLANK, ORIGINALS, OTHER_RULES, SPAWN_RULES, UNREADABLE } from "./testing/agy"
import {
  BLOCK_STOP,
  claudeVersionFile,
  hookCommand,
  hookEntries,
  hasOurHooks,
  kimiHookRules,
  shellQuote,
  mergeHooks,
  musePlugin,
  opencodePlugin,
} from "./hooks"
import { kimiHooks, kimiHooksToml } from "./kimi"
import { goneHookClients } from "./install"
import {
  type Added,
  agyRules,
  MESSAGING_TOOLS,
  manifestFile,
  mountEngines,
  parseSetupArgs,
  relaySetup,
  type RunResult,
  SETUP_HARNESSES,
  SETUP_HELP,
  type SetupOptions,
  verifyMount,
  verifyMusePlugin,
  whichOnPath,
} from "./setup"

const SERVER = "scp"
const CODE_NOTICE = "Claude Code sessions with swarm hooks and workers started with swarm spawn get short names"
const RULES = agyRules().length

interface Fixture {
  home: string
  env: Record<string, string>
  swarm: string
  calls: string[][]
  cwds: (string | undefined)[]
  files: Record<"claude" | "codex" | "grok" | "opencode" | "opencodec" | "muse" | "agy" | "agySettings" | "museInstalled" | "kimi" | "kimiConfig", string>
}

/** a Kimi config with a hook of the user's, a comment and a table after it */
const KIMI_CONFIG = 'default_model = "k"\n\n[[hooks]]\nevent = "Stop" # mine\ncommand = "say done"\n\n# keep me\n[mcp]\ndefault_deferred = true\n'

function put(file: string, content: string, mode: number) {
  mkdirSync(dirname(file), { recursive: true })
  writeFileSync(file, content)
  chmodSync(file, mode)
}

function fixture(): Fixture {
  const home = mkdtempSync(join(process.env.HOME!, "setup-"))
  const files = {
    claude: join(home, ".claude.json"),
    codex: join(home, ".codex", "config.toml"),
    grok: join(home, ".grok", "config.toml"),
    opencode: join(home, ".config", "opencode", "opencode.json"),
    opencodec: join(home, ".config", "opencode", "opencode.jsonc"),
    muse: join(home, ".config", "muse", "settings.json"),
    agy: join(home, ".gemini", "config", "mcp_config.json"),
    agySettings: join(home, ".gemini", "antigravity-cli", "settings.json"),
    museInstalled: join(home, ".local", "share", "muse", "plugins", "installed.json"),
    kimi: join(home, ".kimi-code", "mcp.json"),
    kimiConfig: join(home, ".kimi-code", "config.toml"),
  }
  put(files.kimiConfig, KIMI_CONFIG, 0o600)
  put(
    files.claude,
    `${JSON.stringify({ numStartups: 3, mcpServers: { other: { type: "stdio", command: "x", args: [] } }, projects: { "/a": {} } }, null, 2)}\n`,
    0o600,
  )
  put(files.codex, '# keep me\nmodel = "o3"\n\n[mcp_servers.other]\ncommand = "foo"\n', 0o600)
  put(files.grok, "[cli]\nauto_update = false\n", 0o600)
  put(files.opencode, `${JSON.stringify({ $schema: "https://opencode.ai/config.json", provider: { x: {} } }, null, 2)}\n`, 0o600)
  put(files.opencodec, '{ "$schema": "https://opencode.ai/config.json" }\n', 0o644)
  put(files.muse, `${JSON.stringify({ schema_version: 1, tui: { theme: "dark" }, contributor_mode_enabled: false }, null, 4)}\n`, 0o644)
  put(files.agy, "", 0o600)
  put(files.agySettings, `${JSON.stringify({ permissions: { allow: ["command(swarm)"] }, trustedWorkspaces: [] }, null, 2)}\n`, 0o600)
  for (const rel of [
    ".local/bin/claude",
    ".local/bin/codex",
    ".local/bin/muse",
    ".local/bin/agy",
    ".opencode/bin/opencode",
    ".grok/bin/grok",
    "bin/kimi",
    "bin/swarm",
  ])
    put(join(home, rel), "#!/bin/sh\n", 0o755)
  mkdirSync(join(home, "work"))
  return {
    home,
    env: { HOME: home, PATH: join(home, "bin"), XDG_CONFIG_HOME: join(home, ".config"), CODEX_HOME: join(home, ".codex") },
    swarm: join(home, "bin", "swarm"),
    calls: [],
    cwds: [],
    files,
  }
}

/** existing mounts with custom fields, agy rules and a local Claude mount */
function lived(f: Fixture) {
  const claude = readJson(f.files.claude)
  claude.mcpServers[SERVER] = { type: "stdio", command: "swarm", args: ["mcp", "--harness", "claude"], env: { SCP_NAME: "cc-secret-name" } }
  claude.projects["/tmp/proj"] = { mcpServers: { [SERVER]: { type: "stdio", command: "swarm", args: ["mcp"] } } }
  writeFileSync(f.files.claude, JSON.stringify(claude, null, 2))
  writeFileSync(
    f.files.codex,
    `${readFileSync(f.files.codex, "utf8")}\n[mcp_servers.${SERVER}]\ncommand = "swarm"\nargs = ["mcp", "--harness", "codex"]\nstartup_timeout_sec = 30\n\n[mcp_servers.${SERVER}.env]\nSCP_NAME = "cx-secret-name"\n`,
  )
  writeFileSync(f.files.grok, `[mcp_servers.${SERVER}]\ncommand = "swarm"\nargs = ["mcp", "--harness", "grok"]\n`)
  const opencode = readJson(f.files.opencode)
  opencode.mcp = {
    [SERVER]: { type: "local", command: ["swarm", "mcp", "--harness", "opencode"], enabled: true, environment: { SCP_NAME: "oc-secret-name" }, timeout: 9000 },
  }
  writeFileSync(f.files.opencode, JSON.stringify(opencode, null, 2))
  const muse = readJson(f.files.muse)
  muse.mcpServers = { [SERVER]: { type: "stdio", command: "swarm", args: ["mcp", "--harness", "muse"], mode: "required", env: { A: "b" } } }
  writeFileSync(f.files.muse, JSON.stringify(muse, null, 4))
  writeFileSync(
    f.files.agy,
    JSON.stringify({ mcpServers: { [SERVER]: { args: ["mcp", "--harness", "agy"], command: "swarm", disabled: false, timeout: 5000 } } }, null, 2),
  )
  writeFileSync(f.files.agySettings, JSON.stringify({ permissions: { allow: ["command(swarm)", ...agyRules()] }, trustedWorkspaces: [] }, null, 2))
  put(f.files.kimi, JSON.stringify({ mcpServers: { [SERVER]: { command: "swarm", args: ["mcp", "--harness", "kimi"], startupTimeoutMs: 5000 } } }), 0o600)
}

// biome-ignore lint/suspicious/noExplicitAny: Harness fixtures have different config schemas.
type FixtureConfig = Record<string, any>

const readJson = (file: string) => JSON.parse(readFileSync(file, "utf8") || "{}") as FixtureConfig
const mode = (file: string) => statSync(file).mode & 0o777
const sha = (text: string) => `sha256:${createHash("sha256").update(text).digest("hex")}`

function tomlWithout(text: string, name: string): string {
  const lines = text.split("\n")
  const kept: string[] = []
  let skipping = false
  for (const line of lines) {
    if (/^\[/.test(line)) skipping = line.startsWith(`[mcp_servers.${name}]`) || line.startsWith(`[mcp_servers.${name}.`)
    if (!skipping) kept.push(line)
  }
  return kept.join("\n").replace(/\n+$/, "\n")
}

const HELP = "  swarm mcp [--as NAME]\n  swarm hook <harness> [event]\n"

/** --env pairs before the server name, the command after `--` */
function addArgs(args: string[]): { env: Record<string, string>; command: string[] } {
  const dash = args.indexOf("--")
  const env: Record<string, string> = {}
  for (let i = 0; i < dash; i++) if (args[i] === "--env") env[args[i + 1]!.split("=")[0]!] = args[i + 1]!.split("=").slice(1).join("=")
  return { env, command: dash >= 0 ? args.slice(dash + 1) : [] }
}

/** stands in for the harness CLIs: edits the fixture files the way each one does (agy resets the file mode, grok and codex rewrite the whole entry) */
function fakeRun(f: Fixture, options: { relayHelp?: (bin: string) => string; fail?: string } = {}) {
  const run = (argv: string[], cwd?: string): Omit<RunResult, "timedOut"> => {
    f.calls.push(argv)
    f.cwds.push(cwd)
    const [cli, ...args] = argv
    const name = basename(cli!)
    if (args.at(-2) === "help" && args.at(-1) === "--all") return { code: 0, output: options.relayHelp?.(cli!) ?? HELP }
    if (name === "claude" && args[0] === "--version") return { code: 0, output: "2.1.100 (Claude Code)\n" }
    if (options.fail === name && args[1] !== "list" && args[1] !== "get") return { code: 1, output: "boom\n" }
    const { env, command } = addArgs(args)
    switch (name) {
      case "claude": {
        const config = existsSync(f.files.claude) ? readJson(f.files.claude) : {}
        config.mcpServers ??= {}
        const servers = config.mcpServers
        if (args[1] === "add") {
          if (servers[SERVER]) return { code: 1, output: `MCP server ${SERVER} already exists in user config\n` }
          servers[SERVER] = { type: "stdio", command: command[0], args: command.slice(1), env: {} }
        } else if (args[1] === "add-json") servers[args[4]!] = JSON.parse(args[5]!)
        else if (args[1] === "remove") delete servers[SERVER]
        else if (args[1] === "get") {
          const s = servers[SERVER]
          if (!s) return { code: 1, output: `No MCP server named "${SERVER}". Run \`claude mcp add\` to add one.\n` }
          return {
            code: 0,
            output: `${SERVER}:\n  Scope: User config (available in all your projects)\n  Status: ✔ Connected\n  Type: stdio\n  Command: ${s.command}\n  Args: ${s.args.join(" ")}\n`,
          }
        }
        writeFileSync(f.files.claude, `${JSON.stringify(config, null, 2)}\n`)
        return { code: 0, output: "" }
      }
      case "codex":
      case "grok": {
        const file = name === "codex" ? f.files.codex : f.files.grok
        const text = existsSync(file) ? readFileSync(file, "utf8") : ""
        if (args[1] === "list") {
          const servers = (Bun.TOML.parse(text) as FixtureConfig).mcp_servers ?? {}
          const argv = (server: string) => [servers[server].command, ...(servers[server].args ?? [])]
          if (name === "grok")
            return {
              code: 0,
              output: Object.keys(servers)
                .map((server) => `  ${server}: ${argv(server).join(" ")}\n`)
                .join(""),
            }
          return {
            code: 0,
            output: `Name  Command  Args  Env  Cwd  Status  Auth\n${Object.keys(servers)
              .map((server) => `${server}  ${servers[server].command}  ${(servers[server].args ?? []).join(" ")}  -  -  enabled  Unsupported\n`)
              .join("")}`,
          }
        }
        const without = tomlWithout(text, SERVER)
        const envTable = Object.keys(env).length
          ? `\n[mcp_servers.${SERVER}.env]\n${Object.entries(env)
              .map(([key, value]) => `${key} = ${JSON.stringify(value)}\n`)
              .join("")}`
          : ""
        writeFileSync(
          file,
          args[1] === "add"
            ? `${without}\n[mcp_servers.${SERVER}]\ncommand = ${JSON.stringify(command[0])}\nargs = ${JSON.stringify(command.slice(1))}\n${envTable}`
            : without,
        )
        return { code: 0, output: "" }
      }
      case "agy": {
        const config = readJson(f.files.agy)
        config.mcpServers ??= {}
        const servers = config.mcpServers
        if (args[1] === "list")
          return {
            code: 0,
            output:
              Object.keys(servers)
                .map((server) => `${server}  stdio  enabled  ${[servers[server].command, ...servers[server].args].join(" ")}\n`)
                .join("") || "No MCP servers configured.\n",
          }
        if (args[1] === "add") servers[SERVER] = { args: command.slice(1), command: command[0], disabled: false, ...(Object.keys(env).length ? { env } : {}) }
        else delete servers[SERVER]
        writeFileSync(f.files.agy, `${JSON.stringify(config, null, 2)}\n`)
        chmodSync(f.files.agy, 0o644)
        return { code: 0, output: "" }
      }
      case "opencode": {
        let servers: Record<string, unknown>
        try {
          servers = readJson(f.files.opencode).mcp ?? {}
        } catch {
          return { code: 1, output: "Config file is not valid JSON\n" }
        }
        return {
          code: 0,
          output: Object.keys(servers)
            .map((server) => `\x1b[0m●  ✓ ${server} \x1b[90mconnected\n`)
            .join(""),
        }
      }
      case "muse": {
        if (args[0] !== "plugins") break
        const installed = existsSync(f.files.museInstalled) ? readJson(f.files.museInstalled) : { version: 1, plugins: {} }
        if (args[1] === "list") return { code: 0, output: JSON.stringify({ plugins: Object.values(installed.plugins).map((record) => ({ record })) }) }
        if (args[1] === "inspect") {
          const record = installed.plugins[args[2]!]
          if (!record) return { code: 1, output: `plugin \`${args[2]}\` is not installed\n` }
          return { code: 0, output: JSON.stringify({ runtime_capabilities: [{ status: record.reviewed ? "trusted_enabled" : "review_needed" }] }) }
        }
        if (args[1] === "install") {
          const manifest = readFileSync(join(args[2]!, ".muse-plugin", "plugin.json"), "utf8")
          installed.plugins[SERVER] = {
            id: SERVER,
            enabled: installed.plugins[SERVER]?.enabled ?? true,
            trust: "user-local",
            source: { provenance: "native-local", path: args[2] },
            manifest_sha256: sha(manifest),
            reviewed: false,
          }
        } else if (args[1] === "enable") {
          if (!installed.plugins[args[2]!]) return { code: 1, output: `plugin \`${args[2]}\` is not installed\n` }
          installed.plugins[args[2]!].enabled = true
        } else if (args[1] === "approve") {
          if (!installed.plugins[args[2]!]) return { code: 1, output: `plugin \`${args[2]}\` is not installed\n` }
          installed.plugins[args[2]!].reviewed = true
        } else if (args[1] === "remove") {
          if (!installed.plugins[args[2]!]) return { code: 1, output: `plugin \`${args[2]}\` is not installed\n` }
          delete installed.plugins[args[2]!]
        }
        put(f.files.museInstalled, JSON.stringify(installed), 0o644)
        return { code: 0, output: "" }
      }
    }
    return { code: 127, output: `unexpected ${argv.join(" ")}\n` }
  }
  return (argv: string[], cwd?: string): RunResult => ({ ...run(argv, cwd), timedOut: false })
}

function setup(f: Fixture, options: SetupOptions = {}, run = fakeRun(f), which = (name: string) => whichOnPath(name, f.env), env = f.env) {
  const lines: string[] = []
  const errors: string[] = []
  const code = relaySetup(options, {
    env,
    cwd: join(f.home, "work"),
    out: (line) => lines.push(line),
    err: (line) => errors.push(line),
    now: new Date(2026, 9, 15, 12, 0, 0),
    which,
    run,
  })
  return { code, text: lines.join("\n"), errors }
}

function snapshot(root: string): Record<string, string> {
  const files: Record<string, string> = {}
  const walk = (dir: string) => {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const path = join(dir, entry.name)
      if (entry.isDirectory()) walk(path)
      else if (entry.isSymbolicLink()) files[path] = `-> ${realpathSync(path)}`
      else files[path] = `${mode(path).toString(8)} ${readFileSync(path, "utf8")}`
    }
  }
  walk(root)
  return files
}

function withCodeHandles(f: Fixture, before: Record<string, string>) {
  return { ...before, [join(f.home, ".config/scp/config.json")]: '600 {\n  "handles": "code"\n}\n' }
}

const mutating = (f: Fixture) => f.calls.filter((argv) => ["add", "add-json", "remove", "install", "enable", "approve"].includes(argv[2]!))
const userHooks = (f: Fixture) => ({
  claude: join(f.home, ".claude", "settings.json"),
  codex: join(f.home, ".codex", "hooks.json"),
  opencode: join(f.home, ".config", "opencode", "plugin", "scp.ts"),
  agy: join(f.home, ".gemini", "config", "hooks.json"),
  muse: join(f.home, ".config", "scp", "muse-plugin", ".muse-plugin", "plugin.json"),
})
const museDir = (f: Fixture) => join(f.home, ".config", "scp", "muse-plugin")
const argvOf = (f: Fixture, harness: string) => [f.swarm, "mcp", "--harness", harness]

describe("relay setup", () => {
  test("the dry run prints a step per harness, mounting PATH's swarm by its path, and writes nothing", () => {
    const f = fixture()
    expect(whichOnPath("sh", f.env)).toBeUndefined()
    const before = snapshot(f.home)
    const { code, text } = setup(f)
    expect(code).toBe(0)
    expect(snapshot(f.home)).toEqual(before)
    expect(f.calls.map((argv) => argv.slice(1).join(" "))).toEqual(["help --all"])
    expect(text).toContain("dry run, nothing is written")
    expect(text).toContain("mounts run: ~/bin/swarm (swarm on PATH, by that path, so a harness started without your PATH finds it)")
    expect(text).toContain(`$ claude mcp add --scope user scp -- ${f.swarm} mcp --harness claude`)
    expect(text).toContain(`$ codex mcp add scp -- ${f.swarm} mcp --harness codex`)
    expect(text).toContain(`$ grok mcp add --scope user scp -- ${f.swarm} mcp --harness grok`)
    expect(text).toContain(`$ agy mcp add scp -- ${f.swarm} mcp --harness agy`)
    expect(text).toContain(`mcp.scp = ${JSON.stringify({ type: "local", command: argvOf(f, "opencode"), enabled: true })}`)
    expect(text).toContain(`mcpServers.scp = ${JSON.stringify({ type: "stdio", command: f.swarm, args: argvOf(f, "muse").slice(1), mode: "optional" })}`)
    expect(text).toContain(`add ${RULES} permissions.allow rules to ~/.gemini/antigravity-cli/settings.json`)
    expect(text).toContain("hooks: merge the swarm hooks into ~/.claude/settings.json")
    expect(text).toContain(`mcpServers.scp = ${JSON.stringify({ command: f.swarm, args: argvOf(f, "kimi").slice(1), deferred: false })}`)
    expect(text).toContain("hooks: merge the swarm hooks into ~/.kimi-code/config.toml")
    expect(text).toContain("14 changes planned")
    expect(
      text
        .split("\n")
        .filter((line) => !line.startsWith("      "))
        .join("\n"),
    ).not.toContain(f.home)
  })

  test("--write mounts every harness, keeps other keys, their order, comments and modes, and backs each file up", () => {
    const f = fixture()
    const before = snapshot(f.home)
    const { code, text } = setup(f, { write: true })
    expect(code).toBe(0)
    const claude = readJson(f.files.claude)
    expect(Object.keys(claude)).toEqual(["numStartups", "mcpServers", "projects"])
    expect(claude.mcpServers).toEqual({
      other: { type: "stdio", command: "x", args: [] },
      [SERVER]: { type: "stdio", command: f.swarm, args: ["mcp", "--harness", "claude", "--channels"], env: {} },
    })
    const codex = readFileSync(f.files.codex, "utf8")
    expect(codex).toStartWith('# keep me\nmodel = "o3"\n\n[mcp_servers.other]\ncommand = "foo"\n')
    expect((Bun.TOML.parse(codex) as FixtureConfig).mcp_servers[SERVER]).toEqual({ command: f.swarm, args: ["mcp", "--harness", "codex"] })
    expect((Bun.TOML.parse(readFileSync(f.files.grok, "utf8")) as FixtureConfig).mcp_servers[SERVER].args).toEqual(["mcp", "--harness", "grok"])
    const opencode = readJson(f.files.opencode)
    expect(Object.keys(opencode)).toEqual(["$schema", "provider", "mcp"])
    expect(opencode.mcp[SERVER]).toEqual({ type: "local", command: argvOf(f, "opencode"), enabled: true })
    expect(readFileSync(f.files.opencodec, "utf8")).toBe('{ "$schema": "https://opencode.ai/config.json" }\n')
    const muse = readFileSync(f.files.muse, "utf8")
    expect(Object.keys(JSON.parse(muse))).toEqual(["schema_version", "tui", "contributor_mode_enabled", "mcpServers"])
    expect(muse).toContain('\n    "tui": {\n        "theme": "dark"\n    },')
    expect(JSON.parse(muse).mcpServers[SERVER]).toEqual({ type: "stdio", command: f.swarm, args: ["mcp", "--harness", "muse"], mode: "optional" })
    expect(readJson(f.files.agy).mcpServers[SERVER]).toEqual({ args: ["mcp", "--harness", "agy"], command: f.swarm, disabled: false })
    expect(readJson(f.files.agySettings)).toEqual({ permissions: { allow: ["command(swarm)", ...agyRules()] }, trustedWorkspaces: [] })
    expect(agyRules()).toContain("mcp(scp/relay_send)")
    for (const [file, perms] of [
      [f.files.claude, 0o600],
      [f.files.codex, 0o600],
      [f.files.grok, 0o600],
      [f.files.opencode, 0o600],
      [f.files.muse, 0o644],
      [f.files.agy, 0o600],
      [f.files.agySettings, 0o600],
    ] as const) {
      expect(mode(file)).toBe(perms)
      const saved = `${file}.bak-20261015120000`
      expect(snapshot(dirname(file))[saved]).toBe(before[file])
    }
    expect(text).toContain("claude: mounted (claude mcp get scp: Status: ✔ Connected)")
    expect(text).toContain("opencode: mounted (opencode mcp list: ●  ✓ scp connected)")
    for (const harness of ["codex", "grok", "agy"])
      expect(text).toContain(`\n  ${harness}: configured (${harness} mcp list lists it; ${harness} does not start servers to check them)`)
    expect(text).toContain(`agy permissions: ${RULES} of ${RULES} relay tool rules`)
    expect(text).toContain("muse: configured in ~/.config/muse/settings.json")
    expect(readJson(f.files.kimi)).toEqual({ mcpServers: { [SERVER]: { command: f.swarm, args: ["mcp", "--harness", "kimi"], deferred: false } } })
    expect(mode(f.files.kimi)).toBe(0o600)
    expect(text).toContain("kimi: configured in ~/.kimi-code/mcp.json (Kimi has no MCP listing command)")
  })

  test("setup help distinguishes Kimi prompt delivery from after-tool delivery", () => {
    expect(SETUP_HELP).toContain("hand the model new messages after tools and with prompts (with prompts only for Kimi)")
  })

  test("a kimi on PATH is skipped until the Kimi Code home exists", () => {
    const f = fixture()
    const home = dirname(f.files.kimi)
    renameSync(home, join(f.home, ".kimi"))
    const before = snapshot(f.home)
    for (const options of [{}, { write: true }, { write: true, hooks: false }]) {
      const { code, text } = setup(f, { harness: "kimi", ...options })
      expect(code).toBe(0)
      expect(text.split("\n").filter((line) => line.includes("skipped"))).toEqual([
        "  skipped, no Kimi Code home at ~/.kimi-code: if this `kimi` is Kimi Code, run it once and rerun setup (the Python kimi-cli is not supported).",
      ])
      expect(text).toContain("no changes planned")
      expect(text).not.toContain("everything is in place")
      expect(text).not.toContain("kimi: configured")
      expect(existsSync(home)).toBe(false)
      expect(snapshot(f.home)).toEqual(options.write ? withCodeHandles(f, before) : before)
      if (!options.write) expect(text).not.toContain(CODE_NOTICE)
    }
    mkdirSync(home)
    f.env.KIMI_CODE_HOME = ""
    const result = setup(f, { harness: "kimi", write: true })
    expect(result.code).toBe(0)
    expect(result.text).toContain("kimi: configured in ~/.kimi-code/mcp.json")
    expect(kimiHooks(readFileSync(f.files.kimiConfig, "utf8"))).toEqual(kimiHookRules())
  })

  test("KIMI_CODE_HOME controls both detection and the files setup writes", () => {
    const f = fixture()
    const home = join(f.home, "custom")
    f.env.KIMI_CODE_HOME = home
    const options = { harness: "kimi", write: true }
    expect(setup(f, options).text).toContain("skipped, no Kimi Code home at ~/custom:")
    expect(existsSync(home)).toBe(false)
    f.env.KIMI_CODE_HOME = f.files.kimiConfig
    expect(setup(f, options).text).toContain("skipped, no Kimi Code home at ~/.kimi-code/config.toml:")
    f.env.KIMI_CODE_HOME = home
    mkdirSync(home)
    renameSync(dirname(f.files.kimi), join(f.home, ".kimi"))
    expect(setup(f, options).code).toBe(0)
    expect(readJson(join(home, "mcp.json")).mcpServers.scp.command).toBe(f.swarm)
    expect(kimiHooks(readFileSync(join(home, "config.toml"), "utf8"))).toEqual(kimiHookRules())
    expect(existsSync(dirname(f.files.kimi))).toBe(false)
    f.env.KIMI_CODE_HOME = ""
    const undo = setup(f, { ...options, undo: true })
    expect(undo.code).toBe(0)
    expect(undo.text).not.toContain("skipped")
    expect(existsSync(join(home, "mcp.json"))).toBe(false)
    expect(existsSync(join(home, "config.toml"))).toBe(false)
    expect(readdirSync(home).sort()).toEqual([expect.stringMatching(/^config\.toml\.bak-\d+$/), expect.stringMatching(/^mcp\.json\.bak-\d+$/)])
    expect(existsSync(manifestFile(f.env))).toBe(false)
  })

  test.each(["mcp", "hooks"])("Kimi undo keeps only the pre-existing empty file (%s)", (existing) => {
    const f = fixture()
    const { kimi, kimiConfig } = f.files
    if (existing === "mcp") {
      writeFileSync(kimi, '{"mcpServers":{}}')
      rmSync(kimiConfig)
    } else writeFileSync(kimiConfig, "")
    const options = { harness: "kimi", write: true }
    expect(setup(f, options).code).toBe(0)
    expect(setup(f, options).code).toBe(0)
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    if (existing === "mcp") {
      expect(readJson(kimi)).toEqual({ mcpServers: {} })
      expect(existsSync(kimiConfig)).toBe(false)
    } else {
      expect(readFileSync(kimiConfig, "utf8")).toBe("")
      expect(existsSync(kimi)).toBe(false)
    }
  })

  test("Kimi undo removes files setup recreated after deletion", () => {
    const f = fixture()
    const { kimi, kimiConfig } = f.files
    const options = { harness: "kimi", write: true }
    writeFileSync(kimi, '{"mcpServers":{}}')
    writeFileSync(kimiConfig, "")
    expect(setup(f, options).code).toBe(0)
    rmSync(kimi)
    rmSync(kimiConfig)
    expect(setup(f, options).code).toBe(0)
    expect(readJson(manifestFile(f.env)).added).toEqual([
      { harness: "kimi", kind: "mcp", file: kimi, created: "file" },
      { harness: "kimi", kind: "hooks", file: kimiConfig, created: "file" },
    ])
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    expect(existsSync(kimi)).toBe(false)
    expect(existsSync(kimiConfig)).toBe(false)
  })

  function rewriteKimi(f: Fixture, afterPlan?: () => void) {
    const bin = join(f.home, "new", "swarm")
    put(bin, "#!/bin/sh\n", 0o755)
    const code = relaySetup(
      { harness: "kimi", write: true, bin, blockStop: true },
      {
        env: f.env,
        cwd: join(f.home, "work"),
        run: fakeRun(f),
        out: (line) => {
          if (line === "kimi:") afterPlan?.()
        },
      },
    )
    expect(code).toBe(0)
    expect(readJson(f.files.kimi).mcpServers.scp.command).toBe(bin)
    expect(kimiHooks(readFileSync(f.files.kimiConfig, "utf8"))).toEqual(kimiHookRules({ blockStop: true }))
  }

  test("Kimi undo removes files setup rewrote after a fresh install", () => {
    for (const overlap of [false, true]) {
      const f = fixture()
      const { kimi, kimiConfig } = f.files
      const options = { harness: "kimi", write: true }
      rmSync(kimiConfig)
      const install = () => expect(setup(f, options).code).toBe(0)
      if (!overlap) install()
      rewriteKimi(f, () => {
        if (overlap) install()
      })
      expect(setup(f, { ...options, undo: true }).code).toBe(0)
      expect([existsSync(kimi), existsSync(kimiConfig)]).toEqual([false, false])
    }
  })

  test("Kimi undo keeps files setup created when the user edited them and setup ran again", () => {
    const f = fixture()
    const { kimi, kimiConfig } = f.files
    const options = { harness: "kimi", write: true }
    rmSync(kimiConfig)
    expect(setup(f, options).code).toBe(0)
    const other = { command: "mine" }
    const user = 'default_model = "k"\n'
    writeFileSync(kimi, JSON.stringify({ mcpServers: { ...readJson(kimi).mcpServers, other } }))
    writeFileSync(kimiConfig, user + readFileSync(kimiConfig, "utf8"))
    rewriteKimi(f)
    expect(readJson(manifestFile(f.env)).added).toEqual([
      { harness: "kimi", kind: "mcp", file: kimi, created: "file" },
      { harness: "kimi", kind: "hooks", file: kimiConfig, created: "file" },
    ])
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    expect(readJson(kimi)).toEqual({ mcpServers: { other } })
    expect(readFileSync(kimiConfig, "utf8")).toBe(user)
  })

  test("Kimi undo keeps files the user replaced after setup planned a rewrite", () => {
    const f = fixture()
    const { kimi, kimiConfig } = f.files
    const options = { harness: "kimi", write: true }
    rmSync(kimiConfig)
    expect(setup(f, options).code).toBe(0)
    rewriteKimi(f, () => {
      writeFileSync(kimi, '{"mcpServers":{}}')
      writeFileSync(kimiConfig, "")
    })
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    expect([existsSync(kimi), existsSync(kimiConfig)]).toEqual([true, true])
    expect(readJson(kimi)).toEqual({ mcpServers: {} })
    expect(readFileSync(kimiConfig, "utf8")).toBe("")
  })

  test("Kimi undo keeps files the user replaced before setup ran again", () => {
    const f = fixture()
    const { kimi, kimiConfig } = f.files
    const options = { harness: "kimi", write: true }
    rmSync(kimiConfig)
    expect(setup(f, options).code).toBe(0)
    rmSync(kimi)
    rmSync(kimiConfig)
    writeFileSync(kimi, '{"mcpServers":{}}')
    writeFileSync(kimiConfig, "")
    expect(setup(f, options).code).toBe(0)
    expect(readJson(manifestFile(f.env)).added).toEqual([
      { harness: "kimi", kind: "mcp", file: kimi },
      { harness: "kimi", kind: "hooks", file: kimiConfig },
    ])
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    expect(readJson(kimi)).toEqual({ mcpServers: {} })
    expect(readFileSync(kimiConfig, "utf8")).toBe("")
  })

  test("Kimi undo keeps user edits in both files setup created", () => {
    const f = fixture()
    const { kimi, kimiConfig } = f.files
    rmSync(kimiConfig)
    const options = { harness: "kimi", write: true }
    expect(setup(f, options).code).toBe(0)
    const added = readJson(manifestFile(f.env)).added
    const other = { command: "mine" }
    writeFileSync(kimi, JSON.stringify({ mcpServers: { ...readJson(kimi).mcpServers, other } }))
    writeFileSync(kimiConfig, `${KIMI_CONFIG}\n${readFileSync(kimiConfig, "utf8")}`)
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    expect(readJson(kimi)).toEqual({ mcpServers: { other } })
    expect(readFileSync(kimiConfig, "utf8")).toBe(KIMI_CONFIG)
    expect(added).toEqual([
      { harness: "kimi", kind: "mcp", file: kimi, created: "file" },
      { harness: "kimi", kind: "hooks", file: kimiConfig, created: "file" },
    ])
  })

  test("Kimi undo removes empty files setup created even after the mount and hooks are gone", () => {
    const f = fixture()
    const { kimi, kimiConfig } = f.files
    rmSync(kimiConfig)
    const options = { harness: "kimi", write: true }
    expect(setup(f, options).code).toBe(0)
    writeFileSync(kimi, '{"mcpServers":{}}')
    writeFileSync(kimiConfig, " \r\n\t")
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    expect(existsSync(kimi)).toBe(false)
    expect(existsSync(kimiConfig)).toBe(false)
  })

  test.each([".kimi-code/bin/kimi", ".local/bin/kimi"])("setup configures Kimi Code at ~/%s outside PATH", (rel) => {
    const f = fixture()
    mkdirSync(dirname(join(f.home, rel)), { recursive: true })
    renameSync(join(f.home, "bin/kimi"), join(f.home, rel))
    const { code, text } = setup(f, { harness: "kimi", write: true })
    expect(code).toBe(0)
    expect(text).toContain(`found: kimi (~/${rel})`)
    expect(readJson(f.files.kimi).mcpServers.scp.command).toBe(f.swarm)
    expect(kimiHooks(readFileSync(f.files.kimiConfig, "utf8"))).toEqual([...kimiHooks(KIMI_CONFIG), ...kimiHookRules()])
  })

  test("setup skips ~/.local/bin/kimi outside PATH without a Kimi Code home", () => {
    const f = fixture()
    renameSync(join(f.home, "bin/kimi"), join(f.home, ".local/bin/kimi"))
    renameSync(dirname(f.files.kimi), join(f.home, ".kimi"))
    const before = snapshot(f.home)
    const { code, text } = setup(f, { harness: "kimi", write: true })
    expect(code).toBe(0)
    expect(text).toContain("found: kimi (~/.local/bin/kimi)")
    expect(text).toContain("no changes planned")
    expect(text.split("\n").filter((line) => line.includes("skipped"))).toEqual([
      "  skipped, no Kimi Code home at ~/.kimi-code: if this `kimi` is Kimi Code, run it once and rerun setup (the Python kimi-cli is not supported).",
    ])
    expect(existsSync(dirname(f.files.kimi))).toBe(false)
    expect(text).toContain(CODE_NOTICE)
    expect(snapshot(f.home)).toEqual(withCodeHandles(f, before))
  })

  test("Kimi hooks follow the first line break and leave a CRLF config intact on uninstall", () => {
    const rules = kimiHookRules()
    const tables = kimiHooksToml(undefined, rules).text.replaceAll("\n", "\r\n")
    for (const config of [KIMI_CONFIG.replaceAll("\n", "\r\n"), "# keep  \r\n\r\n", "# first\r\n# second\n# last\r\n"]) {
      const { text } = kimiHooksToml(config, rules)
      expect(text).toBe(`${config}\r\n${tables}`)
      expect(kimiHooksToml(text, rules).text).toBe(text)
      expect(kimiHooksToml(text.trimEnd(), []).text).toBe(config)
      expect(kimiHooksToml(text, [])).toEqual({ text: config, removed: rules.length })
    }
  })

  test("a Kimi config is cut only where a table is wholly ours, and what cannot be read names no line of it", () => {
    expect(kimiHooksToml("hooks = []\n", [])).toEqual({ text: "hooks = []\n", removed: 0 })
    expect(kimiHooksToml("rate = nan\n", [])).toEqual({ text: "rate = nan\n", removed: 0 })
    const extra = '[[hooks]]\nevent = "Stop"\ncommand = "swarm hook kimi"\nmine = 1\n'
    expect(kimiHooksToml(extra, [])).toEqual({ text: extra, removed: 0 })
    expect(kimiHooksToml(extra, kimiHookRules()).text).toStartWith(`${extra}\n[[hooks]]\nevent = "SessionStart"`)
    expect(() => kimiHooksToml('api_key = "secret"\n[bad\n', [])).toThrow(/^it cannot be read as TOML$/)
    expect(() => kimiHooksToml("hooks = []\n", kimiHookRules())).toThrow("its [[hooks]] tables cannot be edited in place")
  })

  test("a second --write changes nothing and takes no backups", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: true }).code).toBe(0)
    const before = snapshot(f.home)
    f.calls.length = 0
    const { code, text } = setup(f, { write: true, hooks: true })
    expect(code).toBe(0)
    expect(mutating(f)).toEqual([])
    expect(snapshot(f.home)).toEqual(before)
    expect(text).toContain("everything is in place; nothing to do")
    expect(text).not.toContain("restart sessions")
    expect(text).toContain(`permissions: ${RULES} relay tool rules already in`)
    expect(setup(f).text).toContain("everything is in place; nothing to do")
  })

  test("an outdated mount is replaced: claude removed then added, the others updated in place", () => {
    const f = fixture()
    const claude = readJson(f.files.claude)
    claude.mcpServers[SERVER] = { type: "stdio", command: "/old/swarm", args: ["mcp"], env: {} }
    writeFileSync(f.files.claude, JSON.stringify(claude))
    writeFileSync(f.files.codex, `${readFileSync(f.files.codex, "utf8")}\n[mcp_servers.${SERVER}]\ncommand = "/old/swarm"\nargs = ["mcp"]\n`)
    const dry = setup(f).text
    expect(dry).toContain("update scp (now: /old/swarm mcp) in ~/.claude.json")
    expect(setup(f, { write: true }).code).toBe(0)
    const claudeCalls = mutating(f).filter((argv) => basename(argv[0]!) === "claude")
    expect(claudeCalls.map((argv) => argv[2])).toEqual(["remove", "add-json"])
    expect(readJson(f.files.claude).mcpServers[SERVER].command).toBe(f.swarm)
    expect((Bun.TOML.parse(readFileSync(f.files.codex, "utf8")) as FixtureConfig).mcp_servers[SERVER].command).toBe(f.swarm)
  })

  test("--hooks installs the relay hooks at user scope for claude, codex, opencode, agy and muse", () => {
    const f = fixture()
    const { code, text } = setup(f, { write: true, hooks: true })
    expect(code).toBe(0)
    const hooks = userHooks(f)
    expect(JSON.stringify(readJson(hooks.claude).hooks.PostToolUse)).toContain("swarm hook claude")
    expect(JSON.stringify(readJson(hooks.claude).hooks.UserPromptSubmit)).toContain("swarm hook claude")
    expect(text.trimEnd().split("\n").at(-1)).toBe("restart sessions started before setup: harnesses read hooks only at session start")
    expect(JSON.stringify(readJson(hooks.codex).hooks.SessionEnd)).toContain("swarm hook codex")
    expect(readFileSync(hooks.opencode, "utf8")).toBe(opencodePlugin())
    expect(readJson(hooks.agy)[SERVER].enabled).toBe(true)
    expect(readJson(hooks.muse)).toEqual(musePlugin())
    expect(f.calls).toContainEqual([join(f.home, ".local/bin/muse"), "plugins", "install", museDir(f), "--scope", "user"])
    expect(f.calls).toContainEqual([join(f.home, ".local/bin/muse"), "plugins", "approve", SERVER])
    expect(readJson(f.files.museInstalled).plugins[SERVER].manifest_sha256).toBe(sha(readFileSync(hooks.muse, "utf8")))
    expect(text).toContain("Codex will skip new or changed swarm hooks until reviewed.")
    expect(text).toContain("Grok runs the Claude Code hooks")
    expect(text).toContain("approves its hooks: a headless muse exec runs no hook Muse holds for review")
    expect(text).toContain("muse hooks: in place in ~/.config/scp/muse-plugin/.muse-plugin/plugin.json")
    expect(text).toContain("muse hooks: installed (muse plugins list)")
    expect(text).toContain(
      "hooks run: ~/bin/swarm for claude and codex, whose desktop apps start them without your PATH; swarm from each harness's PATH for the others (~/bin/swarm here)",
    )
    expect(readFileSync(claudeVersionFile(f.env), "utf8")).toBe("2.1.100\n")
    const kimi = readFileSync(f.files.kimiConfig, "utf8")
    expect(kimi).toStartWith(`${KIMI_CONFIG}\n[[hooks]]\nevent = "SessionStart"\ncommand = "swarm hook kimi"\ntimeout = 10\n`)
    expect(kimiHooks(kimi)).toEqual([{ event: "Stop", command: "say done" }, ...kimiHookRules()])
    expect(kimiHookRules().at(-2)).toEqual({ event: "Stop", command: "swarm hook kimi", timeout: 10 })
    expect(mode(f.files.kimiConfig)).toBe(0o600)
    expect(text).toContain("kimi hooks: in place in ~/.kimi-code/config.toml")
  })

  test("--undo removes what setup added and our hooks, after a dry run that writes nothing", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: true }).code).toBe(0)
    expect(existsSync(manifestFile(f.env))).toBe(true)
    const settings = userHooks(f).claude
    const own = readJson(settings)
    own.hooks.Stop.push({ hooks: [{ type: "command", command: "say done" }] })
    own.theme = "dark"
    writeFileSync(settings, JSON.stringify(own, null, 2))
    const before = snapshot(f.home)
    f.calls.length = 0
    const dry = setup(f, { undo: true, hooks: true })
    expect(dry.code).toBe(0)
    expect(snapshot(f.home)).toEqual(before)
    expect(mutating(f)).toEqual([])
    expect(dry.text).toContain(`remove ${RULES} permissions.allow rules from ~/.gemini/antigravity-cli/settings.json`)

    const { code, text } = setup(f, { undo: true, hooks: true, write: true })
    expect(code).toBe(0)
    expect(readJson(f.files.claude).mcpServers).toEqual({ other: { type: "stdio", command: "x", args: [] } })
    expect(Object.keys((Bun.TOML.parse(readFileSync(f.files.codex, "utf8")) as FixtureConfig).mcp_servers)).toEqual(["other"])
    expect((Bun.TOML.parse(readFileSync(f.files.grok, "utf8")) as FixtureConfig).mcp_servers?.[SERVER]).toBeUndefined()
    expect(readJson(f.files.opencode).mcp).toEqual({})
    expect(readJson(f.files.opencode).provider).toEqual({ x: {} })
    expect(readJson(f.files.muse)).toEqual({ schema_version: 1, tui: { theme: "dark" }, contributor_mode_enabled: false, mcpServers: {} })
    expect(readJson(f.files.agy).mcpServers).toEqual({})
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)"])
    const after = readJson(settings)
    expect(after.theme).toBe("dark")
    expect(after.hooks).toEqual({ Stop: [{ hooks: [{ type: "command", command: "say done" }] }] })
    expect(existsSync(userHooks(f).opencode)).toBe(false)
    expect(readJson(userHooks(f).agy)).toEqual({})
    expect(existsSync(userHooks(f).muse)).toBe(false)
    expect(f.calls).toContainEqual([join(f.home, ".local/bin/muse"), "plugins", "remove", SERVER])
    expect(readJson(f.files.museInstalled).plugins).toEqual({})
    expect(existsSync(f.files.kimi)).toBe(false)
    expect(readFileSync(f.files.kimiConfig, "utf8")).toBe(KIMI_CONFIG)
    expect(text).toContain("kimi: removed in ~/.kimi-code/mcp.json")
    expect(text).toContain("claude: removed (claude mcp get scp)")
    expect(text).toContain("muse: removed in ~/.config/muse/settings.json")
    expect(text).toContain("muse hooks: removed (muse plugins list)")
    expect(existsSync(manifestFile(f.env))).toBe(false)
    expect(setup(f, { undo: true, hooks: true }).text).toContain("nothing to remove")
  })

  test("without swarm on PATH it needs an absolute --bin, mounts that path and skips the hooks", () => {
    const f = fixture()
    const none = () => undefined
    expect(() => setup(f, {}, fakeRun(f), none)).toThrow("swarm is not on PATH: pass --bin")
    expect(() => setup(f, { bin: "bin/swarm" }, fakeRun(f), none)).toThrow("--bin takes an absolute path")
    expect(() => setup(f, { bin: join(f.home, "nope") }, fakeRun(f), none)).toThrow("is not an executable file")
    const { code, text } = setup(f, { bin: f.swarm, write: true, hooks: true }, fakeRun(f), none)
    expect(code).toBe(1)
    expect(text).toContain("1 item marked ! need a fix by hand or a rerun")
    expect(text).toContain("mounts run: ~/bin/swarm (from --bin; they break if that file moves)")
    expect(text).toContain("hooks are skipped until it is there")
    expect(readJson(f.files.claude).mcpServers[SERVER].command).toBe(f.swarm)
    expect(readJson(f.files.opencode).mcp[SERVER].command[0]).toBe(f.swarm)
    expect(existsSync(userHooks(f).claude)).toBe(false)
  })

  test("PATH's swarm is mounted by the path PATH finds, not the file a symlink there points at", () => {
    const f = fixture()
    const real = join(f.home, ".local", "share", "swarm", "swarm")
    put(real, "#!/bin/sh\n", 0o755)
    const link = join(f.home, ".local", "bin", "swarm")
    symlinkSync(real, link)
    const { text } = setup(f, { harness: "claude" }, fakeRun(f), (name) => (name === "swarm" ? link : undefined))
    expect(text).toContain(
      "mounts run: ~/.local/bin/swarm (swarm on PATH, by that path and not its target ~/.local/share/swarm/swarm, so a harness started without your PATH finds it)",
    )
    expect(text).toContain(`-- ${link} mcp --harness claude`)
  })

  test("hooks are skipped when PATH's swarm has no swarm hook, even with a --bin that has one", () => {
    const f = fixture()
    const other = join(f.home, "build", "swarm")
    put(other, "#!/bin/sh\n", 0o755)
    const run = fakeRun(f, { relayHelp: (bin) => (bin === other ? HELP : "usage: swarm session ...\n") })
    const { code, text } = setup(f, { bin: other, hooks: true, write: true }, run)
    expect(code).toBe(1)
    expect(text).toContain("has no `swarm hook`: hooks are skipped until it does")
    expect(existsSync(userHooks(f).claude)).toBe(false)
    expect(readJson(f.files.claude).mcpServers[SERVER].command).toBe(other)
  })

  test("a swarm without the relay shim is refused for --write, and the dry run says so", () => {
    const f = fixture()
    const before = snapshot(f.home)
    const run = fakeRun(f, { relayHelp: () => "usage: swarm session ...\n" })
    for (const options of [{ write: false }, { write: true }] as const) {
      const result = setup(f, options, run)
      expect(result.code).toBe(options.write ? 1 : 0)
      expect(result.text).toContain("has no `swarm mcp`")
      expect(result.text).not.toContain(CODE_NOTICE)
      expect(result.text).not.toContain("handles: code")
      expect(result.text).not.toContain("join: manual")
      expect(snapshot(f.home)).toEqual(before)
    }
  })

  test("a refused write saves and reports only explicit settings before checking the shim", () => {
    for (const options of [{ join: "manual" }, { handles: "code" }, { join: "manual", handles: "code" }] as const) {
      const f = fixture()
      const config = join(f.home, ".config/scp/config.json")
      const before = snapshot(f.home)
      const run = fakeRun(f, {
        relayHelp: () => {
          expect(readJson(config)).toEqual(options)
          return ""
        },
      })
      const { code, text } = setup(f, { write: true, hooks: false, ...options }, run, (name) => (name === "swarm" ? f.swarm : undefined))
      const [word, path] = process.platform === "win32" ? [`'${f.swarm}'`, f.swarm] : ["~/bin/swarm", "~/bin/swarm"]
      expect(code).toBe(1)
      expect(f.calls).toEqual([[f.swarm, "help", "--all"]])
      expect(text.split("\n")).toEqual([
        "swarm setup: applying",
        ...("handles" in options ? ["handles: code"] : []),
        ...("join" in options ? ["join: manual (a session stays off the relay until it runs swarm join <name>)"] : []),
        "hooks: not installed (--no-hooks); only the MCP shim is mounted",
        `mounts run: ${word} (swarm on PATH, by that path, so a harness started without your PATH finds it)`,
        `! ${path} has no \`swarm mcp\` (its \`help --all\` does not list it): update it, or pass --bin with a swarm that has the relay`,
      ])
      const saved = process.platform === "win32" ? "666" : "600"
      expect(snapshot(f.home)).toEqual({ ...before, [config]: `${saved} ${JSON.stringify(options, null, 2)}\n` })
    }
  })

  test("a Muse file with mcp_servers and an unreadable OpenCode file are left alone; the rest is set up", () => {
    const f = fixture()
    writeFileSync(f.files.muse, JSON.stringify({ schema_version: 1, mcp_servers: {} }))
    writeFileSync(f.files.opencode, "{ // a comment\n}")
    const muse = readFileSync(f.files.muse, "utf8")
    const { code, text } = setup(f, { write: true })
    expect(text).toContain("Muse drops every MCP server when both mcp_servers and mcpServers exist")
    expect(text).toMatch(/opencode:\n {2}! mcp: skipped, ~\/\.config\/opencode\/opencode\.json/)
    expect(text).toContain("2 items marked ! need a fix by hand or a rerun")
    expect(readFileSync(f.files.muse, "utf8")).toBe(muse)
    expect(readFileSync(f.files.opencode, "utf8")).toBe("{ // a comment\n}")
    expect(readJson(f.files.claude).mcpServers[SERVER]).toBeDefined()
    expect(code).toBe(1)
    expect(text).toContain("opencode: failed: opencode mcp list does not list scp")
  })

  test("a JSON file written between the plan and the write keeps that write", () => {
    const f = fixture()
    const fake = fakeRun(f)
    const run = (argv: string[], cwd?: string) => {
      if (basename(argv[0]!) === "claude" && argv[2] === "add")
        writeFileSync(f.files.muse, JSON.stringify({ ...readJson(f.files.muse), tui: { theme: "light" } }, null, 4))
      return fake(argv, cwd)
    }
    expect(setup(f, { write: true }, run).code).toBe(0)
    const muse = readJson(f.files.muse)
    expect(muse.tui).toEqual({ theme: "light" })
    expect(muse.mcpServers[SERVER]).toBeDefined()
  })

  test("a failing harness CLI is reported, keeps its backup, is not recorded, and does not stop the others", () => {
    const f = fixture()
    const { code, text } = setup(f, { write: true }, fakeRun(f, { fail: "codex" }))
    expect(code).toBe(1)
    expect(text).toContain("codex mcp: FAILED, codex mcp add exited 1: boom")
    expect(existsSync(`${f.files.codex}.bak-20261015120000`)).toBe(true)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toBeDefined()
    expect(text).toContain("codex: failed: codex mcp list does not list scp")
    expect(
      readJson(manifestFile(f.env))
        .added.filter((item: Added) => item.kind === "mcp")
        .map((item: Added) => item.harness),
    ).not.toContain("codex")
  })

  test("--harness limits the run to one harness; PATH and known locations both detect it", () => {
    const f = fixture()
    const { text } = setup(f, { harness: "agy" })
    expect(text).toContain("found: agy (~/.local/bin/agy)")
    expect(text).not.toContain("claude:")
    expect(text).toContain("3 changes planned")
    const onPath = setup(f, { harness: "claude" }, fakeRun(f), (name) =>
      name === "swarm" ? f.swarm : name === "claude" ? "/opt/elsewhere/claude" : undefined,
    ).text
    expect(onPath).toContain("found: claude (/opt/elsewhere/claude)")
    expect(() => setup(f, { harness: "gemini" })).toThrow("--harness is one of")
    rmHarness(f, ".local/bin/muse")
    expect(setup(f).text).toContain("not installed: muse")
  })

  test("a symlinked settings file is written through the link, and the link stays", () => {
    const f = fixture()
    const real = join(f.home, "dotfiles", "muse.json")
    put(real, readFileSync(f.files.muse, "utf8"), 0o640)
    Bun.spawnSync(["rm", f.files.muse])
    symlinkSync(real, f.files.muse)
    expect(setup(f, { write: true, harness: "muse" }).code).toBe(0)
    expect(readJson(real).mcpServers[SERVER]).toBeDefined()
    expect(mode(real)).toBe(0o640)
    expect(existsSync(`${real}.bak-20261015120000`)).toBe(true)
    expect(readFileSync(f.files.muse, "utf8")).toBe(readFileSync(real, "utf8"))
  })
})

describe("relay setup on a lived-in HOME", () => {
  test("updates keep each entry's own fields: JSON entries merged, CLI ones carry env, and the plan lists what a CLI drops without printing env values", () => {
    const f = fixture()
    lived(f)
    const dry = setup(f).text
    expect(dry).not.toContain("secret-name")
    expect(dry).toContain(
      `$ claude mcp add-json --scope user scp '${JSON.stringify({ type: "stdio", command: f.swarm, args: ["mcp", "--harness", "claude", "--channels"], env: { SCP_NAME: "<kept>" } })}'`,
    )
    expect(dry).toContain(`$ codex mcp add --env SCP_NAME=<kept> scp -- ${f.swarm} mcp --harness codex`)
    expect(dry).toContain("mcp: codex mcp add writes the entry anew and drops startup_timeout_sec from it; the backup keeps them")
    expect(dry).toContain("mcp: agy mcp add writes the entry anew and drops timeout from it; the backup keeps them")
    expect(dry).toContain(`mcp.scp.command = ${JSON.stringify(argvOf(f, "opencode"))}, mcp.scp.enabled = true (its other keys kept)`)
    expect(dry).toContain("mcp: warning, a local-scope scp for /tmp/proj (in ~/.claude.json): in that project it is used instead of the user mount")
    expect(dry).toContain(`permissions: ${RULES} relay tool rules already in`)

    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({
      type: "stdio",
      command: f.swarm,
      args: ["mcp", "--harness", "claude", "--channels"],
      env: { SCP_NAME: "cc-secret-name" },
    })
    expect((Bun.TOML.parse(readFileSync(f.files.codex, "utf8")) as FixtureConfig).mcp_servers[SERVER]).toEqual({
      command: f.swarm,
      args: ["mcp", "--harness", "codex"],
      env: { SCP_NAME: "cx-secret-name" },
    })
    expect(readJson(f.files.opencode).mcp[SERVER]).toEqual({
      type: "local",
      command: argvOf(f, "opencode"),
      enabled: true,
      environment: { SCP_NAME: "oc-secret-name" },
      timeout: 9000,
    })
    expect(readJson(f.files.muse).mcpServers[SERVER]).toEqual({
      type: "stdio",
      command: f.swarm,
      args: ["mcp", "--harness", "muse"],
      mode: "required",
      env: { A: "b" },
    })
  })

  test("a remote scp becomes a local one: its type set and its url and headers dropped, and the plan says so", () => {
    const f = fixture()
    const claude = readJson(f.files.claude)
    claude.mcpServers[SERVER] = { type: "http", url: "https://relay.example/mcp", headers: { Authorization: "Bearer cc-secret" } }
    writeFileSync(f.files.claude, JSON.stringify(claude))
    const opencode = readJson(f.files.opencode)
    opencode.mcp = {
      [SERVER]: { type: "remote", url: "https://relay.example/mcp", headers: { Authorization: "Bearer oc-secret" }, enabled: true, timeout: 9000 },
    }
    writeFileSync(f.files.opencode, JSON.stringify(opencode))
    const muse = readJson(f.files.muse)
    muse.mcpServers = { [SERVER]: { type: "http", url: "https://relay.example/mcp", mode: "required" } }
    writeFileSync(f.files.muse, JSON.stringify(muse))
    const dry = setup(f).text
    expect(dry).not.toContain("secret")
    expect(dry).toContain("(its other keys kept, and url, headers dropped)")
    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({ type: "stdio", command: f.swarm, args: ["mcp", "--harness", "claude", "--channels"] })
    expect(readJson(f.files.opencode).mcp[SERVER]).toEqual({ type: "local", command: argvOf(f, "opencode"), enabled: true, timeout: 9000 })
    expect(readJson(f.files.muse).mcpServers[SERVER]).toEqual({ type: "stdio", command: f.swarm, args: ["mcp", "--harness", "muse"], mode: "required" })
  })

  test("a disabled CLI-written mount is re-added enabled, and the plan says so", () => {
    const f = fixture()
    writeFileSync(
      f.files.codex,
      `${readFileSync(f.files.codex, "utf8")}\n[mcp_servers.${SERVER}]\ncommand = "${f.swarm}"\nargs = ["mcp", "--harness", "codex"]\nenabled = false\n`,
    )
    expect(setup(f, { harness: "codex" }).text).toContain("update scp (now: ~/bin/swarm mcp --harness codex, disabled; setup enables it)")
  })

  test("--undo removes only what setup added: mounts and agy rules that were there before stay", () => {
    const f = fixture()
    lived(f)
    writeFileSync(f.files.grok, "[cli]\nauto_update = false\n")
    expect(setup(f, { write: true, hooks: false }).code).toBe(0)
    expect(readJson(manifestFile(f.env)).added).toEqual([{ harness: "grok", kind: "mcp", file: f.files.grok }])
    const { code, text } = setup(f, { undo: true, write: true, hooks: false })
    expect(code).toBe(0)
    expect((Bun.TOML.parse(readFileSync(f.files.grok, "utf8")) as FixtureConfig).mcp_servers?.[SERVER]).toBeUndefined()
    expect(readJson(f.files.claude).mcpServers[SERVER].command).toBe(f.swarm)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...agyRules()])
    expect(text).toContain("mcp: keeps the scp in ~/.claude.json, which setup did not add")
    expect(text).toContain(`permissions: keeps ${RULES} relay tool rules in ~/.gemini/antigravity-cli/settings.json that setup did not add`)
    expect(existsSync(manifestFile(f.env))).toBe(false)
  })

  test("agy rules from an older tool list get the new tools added once, and --undo removes only those", () => {
    const f = fixture()
    lived(f)
    const added = agyRules().filter((rule) => !OLD_RULES.includes(rule))
    expect(added.length).toBeGreaterThan(0)
    writeFileSync(f.files.agySettings, JSON.stringify({ permissions: { allow: ["command(swarm)", ...OLD_RULES] }, trustedWorkspaces: [] }, null, 2))
    expect(setup(f).text).toContain(`add ${added.length} permissions.allow rules to ~/.gemini/antigravity-cli/settings.json`)
    expect(setup(f, { write: true }).code).toBe(0)
    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...OLD_RULES, ...added])
    expect(readJson(manifestFile(f.env)).added).toContainEqual({ harness: "agy", kind: "rules", file: f.files.agySettings, rules: added })
    expect(setup(f, { undo: true, write: true }).code).toBe(0)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...OLD_RULES])
  })

  test("rules an older setup added are joined by the new tools' rules, and --undo removes all of them", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow = ["command(swarm)", ...OLD_RULES]
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    const manifest = readJson(manifestFile(f.env))
    manifest.added.find((item: Added) => item.kind === "rules")!.rules = OLD_RULES
    writeFileSync(manifestFile(f.env), JSON.stringify(manifest, null, 2))
    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...OLD_RULES, ...agyRules().filter((rule) => !OLD_RULES.includes(rule))])
    expect(new Set(readJson(manifestFile(f.env)).added.find((item: Added) => item.kind === "rules")!.rules)).toEqual(new Set(agyRules()))
    expect(setup(f, { undo: true, write: true }).code).toBe(0)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)"])
  })

  test("agy follows the selected tool list independently of the worker presets", () => {
    const { active, options } = agyTools
    expect(options.A).toEqual(TOOLS.map(({ name }) => name).filter((name) => name !== "relay_spawn"))
    expect(options.B).toEqual(MESSAGING_TOOLS)
    expect(options["B+status"]).toEqual([...MESSAGING_TOOLS, "relay_status"])
    const expected = options[active as keyof typeof options].map((name) => `mcp(${SERVER}/${name})`)
    expect(agyRules()).toEqual(expected)
    const f = fixture()
    const up = setup(f, UP_SETUP)
    expect(up.code).toBe(0)
    expect(up.text.split("\n")[0]).toBe("swarm setup: applying")
    expect(up.errors).toEqual([])
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...expected])
    expect(owned(f)).toEqual(expected)
    expect(setup(f).text).toContain("everything is in place; nothing to do")
  })

  for (const installed of [true, false]) {
    test(`swarm up defers agy rule changes until setup --write (${installed ? "installed" : "prune"})`, () => {
      const f = fixture()
      expect(setup(f, { write: true }).code).toBe(0)
      const agy = join(f.home, ".local/bin/agy")
      if (!installed) renameSync(agy, `${agy}.off`)
      const file = f.files.agySettings
      const path = "~/.gemini/antigravity-cli/settings.json"
      const rules = [SPAWN, "mcp(scp/relay_send)"]
      writeFileSync(file, JSON.stringify({ permissions: { allow: ["command(git)", ...rules] } }))
      const manifest = manifestFile(f.env)
      own(f, rules)
      const settings = readFileSync(file)
      const records = readFileSync(manifest)
      const dry = setup(f)
      expect(dry.code).toBe(0)
      expect(dry.text).toContain(`! permissions: will remove ${SPAWN} from ${path}`)
      for (let run = 0; run < 2; run++) {
        const up = setup(f, UP_SETUP)
        expect(up.code).toBe(0)
        expect(up.errors).toEqual([`swarm up: agy settings ${path} still allow ${SPAWN}. Run swarm setup --write to remove the listed rules.`])
        expect(up.text).not.toContain(SPAWN)
        expect(up.text).not.toContain("marked !")
        expect(up.text).toContain("verify:")
        if (installed) expect(up.text).toContain("agy hooks: in place")
        expect(readFileSync(file)).toEqual(settings)
        expect(readFileSync(manifest)).toEqual(records)
      }
      const write = setup(f, { write: true })
      expect(write.code).toBe(0)
      expect(write.text).toContain(`! permissions: will remove ${SPAWN} from ${path}`)
      expect(write.text).toContain(`! agy permissions: removed ${SPAWN} from ${path}`)
      const kept = rules.slice(1)
      if (installed) kept.push(...agyRules().filter((rule) => !kept.includes(rule)))
      expect(readJson(file).permissions.allow).toEqual(["command(git)", ...kept])
      expect(owned(f)).toEqual(kept)
      const next = setup(f, UP_SETUP)
      expect(next.code).toBe(0)
      expect(next.errors).toEqual([])
      if (!installed) renameSync(`${agy}.off`, agy)
      expect(setup(f, { undo: true, write: true }).code).toBe(0)
      expect(readJson(file).permissions.allow).toEqual(["command(git)"])
    })
  }

  test("swarm up installs mounts and hooks while deferring agy permissions", () => {
    const f = fixture()
    const file = f.files.agySettings
    const rules = [SPAWN]
    const item = { harness: "agy", kind: "rules", file, rules }
    const original = JSON.stringify({ permissions: { allow: rules } })
    writeFileSync(file, original)
    put(manifestFile(f.env), JSON.stringify({ version: 1, added: [item] }), 0o600)
    const up = setup(f, UP_SETUP)
    expect(up.code).toBe(0)
    expect(up.text).toContain("agy mcp: done")
    expect(up.text).toContain("agy hooks: done")
    expect(up.text).toContain("codex hooks: done")
    expect(readFileSync(file, "utf8")).toBe(original)
    expect(readJson(manifestFile(f.env)).added).toContainEqual(item)
  })

  test("skipping the only detected harness, Kimi, still reports agy changes and warnings", () => {
    const f = fixture()
    for (const dir of [".local/bin", ".opencode/bin", ".grok/bin", ".kimi-code"]) renameSync(join(f.home, dir), join(f.home, `${dir}.off`))
    const file = f.files.agySettings
    writeFileSync(file, JSON.stringify({ permissions: { allow: [SPAWN, "mcp(*)"] } }))
    put(manifestFile(f.env), JSON.stringify({ version: 1, added: [{ harness: "agy", kind: "rules", file, rules: [SPAWN] }] }), 0o600)
    const dry = setup(f)
    expect(dry.text).toContain("skipped, no Kimi Code home")
    expect(dry.text).toContain("1 change planned; rerun with --write to apply")
    expect(dry.text).not.toContain("no changes planned")
    const up = setup(f, UP_SETUP)
    expect(up.code).toBe(0)
    expect(up.errors).toHaveLength(1)
    expect(up.errors[0]).toContain(SPAWN)
    expect(up.text).toContain("allows mcp(*) outside setup's allow list")
    expect(readJson(file).permissions.allow).toEqual([SPAWN, "mcp(*)"])
    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(file).permissions.allow).toEqual(["mcp(*)"])
    expect(setup(f).text).toContain("nothing to change; the rules marked ! stay until you remove them")
  })

  test("swarm up refuses an agy removal that appeared after the plan", () => {
    const f = fixture()
    const file = f.files.agySettings
    put(manifestFile(f.env), JSON.stringify({ version: 1, added: [{ harness: "agy", kind: "rules", file, rules: [SPAWN] }] }), 0o600)
    const base = fakeRun(f)
    const run = (argv: string[], cwd?: string) => {
      const result = base(argv, cwd)
      if (basename(argv[0]!) === "agy" && argv[2] === "add") writeFileSync(file, JSON.stringify({ permissions: { allow: [SPAWN] } }))
      return result
    }
    const up = setup(f, UP_SETUP, run)
    expect(up.code).toBe(1)
    expect(up.text).toContain("the agy rules to remove changed after planning")
    expect(readJson(file).permissions.allow).toEqual([SPAWN])
    expect(owned(f)).toEqual([SPAWN])
  })

  test("a rule setup added that is gone is forgotten, so one the user adds back later is theirs", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    own(f, [...agyRules(), SPAWN])
    expect(setup(f).text).toContain("permissions: forget 1 rules setup added to ~/.gemini/antigravity-cli/settings.json that are gone")
    expect(setup(f, { write: true }).code).toBe(0)
    expect(owned(f)).toEqual(agyRules())
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow.push(SPAWN)
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(f.files.agySettings).permissions.allow).toContain(SPAWN)
  })

  test("agy notes extra user rules once and keeps the clean summary", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const rules = ["mcp(scp/relay_peek)", "mcp(scp/relay_rules)", "mcp(*/relay_*peek)"]
    const allow = [...agyRules(), ...rules, rules[0]]
    writeFileSync(f.files.agySettings, JSON.stringify({ permissions: { allow } }))
    for (const options of [{}, { write: true }, UP_SETUP]) {
      const { code, text, errors } = setup(f, options)
      expect(code).toBe(0)
      expect(errors).toEqual([])
      expect(text.split("\n").filter((line) => rules.some((rule) => line.includes(rule)))).toEqual([
        `  permissions: keeps ${rules.join(" ")} in ~/.gemini/antigravity-cli/settings.json`,
      ])
      expect(text).toContain("everything is in place; nothing to do")
      expect(text).not.toContain("!")
    }
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(allow)
    expect(owned(f)).toEqual(agyRules())
  })

  test("swarm up stops warning about a user peek copy after setup removes its own", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const peek = "mcp(scp/relay_peek)"
    const rules = [...agyRules(), peek]
    own(f, rules)
    writeFileSync(f.files.agySettings, JSON.stringify({ permissions: { allow: [...rules, peek] } }))
    expect(setup(f, UP_SETUP).errors[0]).toContain(peek)
    const write = setup(f, { write: true })
    expect(write.code).toBe(0)
    expect(write.text).toContain(`permissions: keeps ${peek} in ~/.gemini/antigravity-cli/settings.json`)
    expect(write.text).toContain(`! agy permissions: removed ${peek}`)
    expect(write.text).not.toContain("still allows")
    const retry = setup(f, UP_SETUP)
    expect(retry.code).toBe(0)
    expect(retry.errors).toEqual([])
    expect(retry.text).not.toContain("!")
    expect(retry.text).not.toContain("still allow")
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(rules)
    expect(owned(f)).toEqual(agyRules())
  })

  test("an old install setup has no record of keeps every rule, and plan and verify name what lets agy run commands", () => {
    const f = fixture()
    const old = TOOLS.map((tool) => `mcp(${SERVER}/${tool.name})`)
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow = ["command(swarm)", ...old]
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    const { code, text } = setup(f, UP_SETUP)
    expect(code).toBe(0)
    expect(text).not.toContain("will remove")
    const extra = old.filter((rule) => rule !== SPAWN && !agyRules().includes(rule)).join(" ")
    expect(text).toContain(`  permissions: keeps ${extra} in ~/.gemini/antigravity-cli/settings.json\n`)
    expect(text).toContain(`  ! permissions: ~/.gemini/antigravity-cli/settings.json allows ${SPAWN} ${STRAY}${SPAWNS}\n`)
    expect(text).toContain(`  agy permissions: ${RULES} of ${RULES} relay tool rules`)
    expect(text).toContain(`  ! agy permissions: ~/.gemini/antigravity-cli/settings.json still allows ${SPAWN} outside setup's allow list${SPAWNS}`)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...old])
    expect(setup(f).text).toContain("nothing to change; the rules marked ! stay until you remove them")
    const undo = setup(f, { undo: true, write: true })
    expect(undo.code).toBe(0)
    expect(undo.text).toContain(`! permissions: ~/.gemini/antigravity-cli/settings.json allows ${SPAWN} ${STRAY}${SPAWNS}`)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...old])
  })

  test("agy names server and tool globs covering relay_spawn in both the plan and verification", () => {
    const f = fixture()
    writeFileSync(f.files.agySettings, JSON.stringify({ permissions: { allow: [...agyRules(), ...SPAWN_RULES, ...OTHER_RULES, SPAWN] } }))
    const { text } = setup(f, { harness: "agy", write: true })
    const rules = SPAWN_RULES.join(" ")
    expect(text).toContain(`  ! permissions: ~/.gemini/antigravity-cli/settings.json allows ${rules} ${STRAY}${SPAWNS}\n`)
    expect(text).toContain(`  ! agy permissions: ~/.gemini/antigravity-cli/settings.json still allows ${rules} outside setup's allow list${SPAWNS}`)
  })

  test("agy treats blank settings as an empty object and restores the original whitespace on undo", () => {
    for (const original of Object.values(BLANK)) {
      const f = fixture()
      const options = { harness: "agy", write: true }
      writeFileSync(f.files.agySettings, original)
      expect(setup(f, UP_SETUP).code).toBe(0)
      expect(readJson(f.files.agySettings).permissions.allow).toEqual(agyRules())
      expect(setup(f, options).code).toBe(0)
      expect(setup(f, { ...options, undo: true }).code).toBe(0)
      expect(readFileSync(f.files.agySettings, "utf8")).toBe(original)
    }
  })

  test("agy reports a changed setup-created file only on undo", () => {
    const f = fixture()
    const file = f.files.agySettings
    rmSync(file)
    const options = { harness: "agy", write: true }
    expect(setup(f, options).code).toBe(0)
    own(f, [SPAWN])
    const note = "keeps ~/.gemini/antigravity-cli/settings.json because it changed after setup created it"
    expect(setup(f, { ...options, undo: true, write: false }).text).toContain(note)
    expect(setup(f, options).text).not.toContain(note)
  })

  test("agy undo restores the exact original bytes, including missing keys and whitespace", () => {
    for (const original of Object.values(ORIGINALS)) {
      const f = fixture()
      writeFileSync(f.files.agySettings, original)
      expect(setup(f, { harness: "agy", write: true }).code).toBe(0)
      expect(readJson(f.files.agySettings).permissions.allow).toContain(agyRules()[0])
      expect(setup(f, { harness: "agy", write: true, undo: true }).code).toBe(0)
      expect(readFileSync(f.files.agySettings, "utf8")).toBe(original)
    }
  })

  test("agy undo removes a settings file setup created only if nothing else changed", () => {
    for (const change of ["", "space", "setting", "rule", "replaced"]) {
      const f = fixture()
      const file = f.files.agySettings
      rmSync(file)
      expect(setup(f, { harness: "agy", write: true }).code).toBe(0)
      const current = readJson(file)
      if (change === "space") writeFileSync(file, `${readFileSync(file, "utf8")} `)
      if (change === "setting") writeFileSync(file, JSON.stringify({ ...current, keep: 123 }))
      if (change === "replaced") writeFileSync(file, '{"keep":123}')
      if (change === "rule") {
        current.permissions.allow.unshift(SPAWN)
        writeFileSync(file, JSON.stringify(current))
      }
      const undo = setup(f, { harness: "agy", write: true, undo: true })
      expect(undo.code).toBe(0)
      if (!change) expect(existsSync(file)).toBe(false)
      else {
        expect(undo.text).toContain("keeps ~/.gemini/antigravity-cli/settings.json")
        expect(readJson(file)).toEqual(
          change === "setting" || change === "replaced" ? { keep: 123 } : change === "rule" ? { permissions: { allow: [SPAWN] } } : {},
        )
      }
    }
  })

  test("agy undo cleans up empty keys when the recorded rules are already gone", () => {
    for (const original of [undefined, '{"keep":true}', '{"permissions":{"deny":[]}}']) {
      const f = fixture()
      const file = f.files.agySettings
      if (original === undefined) rmSync(file)
      else writeFileSync(file, original)
      expect(setup(f, { harness: "agy", write: true }).code).toBe(0)
      const current = readJson(file)
      current.permissions.allow = []
      writeFileSync(file, JSON.stringify(current) + (original === undefined ? "\n" : ""))
      expect(setup(f, { harness: "agy", undo: true, write: true }).code).toBe(0)
      expect(existsSync(file) ? readFileSync(file, "utf8") : undefined).toBe(original)
    }
  })

  test("agy undo of a released manifest preserves the user's rule and formatting", () => {
    const f = fixture()
    const file = f.files.agySettings
    const old = TOOLS.map((tool) => `mcp(${SERVER}/${tool.name})`).filter((rule) => rule !== SPAWN)
    const user = ["command(git)", SPAWN]
    writeFileSync(file, JSON.stringify({ permissions: { allow: [...user, ...old] } }))
    put(manifestFile(f.env), JSON.stringify({ version: 1, added: [{ harness: "agy", kind: "rules", file, rules: old }] }), 0o600)
    expect(setup(f, { harness: "agy", undo: true, write: true }).code).toBe(0)
    expect(readFileSync(file, "utf8")).toBe(JSON.stringify({ permissions: { allow: user } }))
  })

  test("agy ignores and forgets unrelated manifest strings on upgrade and undo", () => {
    for (const undo of [false, true]) {
      const f = fixture()
      const other = ["command(git)", "mcp(other/relay_spawn)", "mcp(*)", "mcp(scp/relay_spawn)extra", "mcp(scp/*)"]
      expect(setup(f, { harness: "agy", write: true }).code).toBe(0)
      writeFileSync(f.files.agySettings, JSON.stringify({ permissions: { allow: [...other, ...agyRules()] } }))
      own(f, [...agyRules(), ...other])
      expect(setup(f, { harness: "agy", write: true, undo }).code).toBe(0)
      expect(readJson(f.files.agySettings).permissions.allow).toEqual(undo ? other : [...other, ...agyRules()])
      if (!undo) expect(owned(f)).toEqual(agyRules())
    }
  })

  test("agy leaves unreadable settings and their recorded rules untouched on write and undo", () => {
    const f = fixture()
    expect(setup(f, { harness: "agy", write: true }).code).toBe(0)
    own(f, [SPAWN])
    for (const bytes of Object.values(UNREADABLE)) {
      writeFileSync(f.files.agySettings, bytes)
      for (const undo of [false, true]) {
        const { code, text } = setup(f, { harness: "agy", write: true, undo })
        expect(code).toBe(1)
        expect(text).toContain("! permissions: could not read agy settings in ~/.gemini/antigravity-cli/settings.json")
        expect(text).toContain("may still allow relay tools")
        expect(readFileSync(f.files.agySettings)).toEqual(bytes)
        expect(owned(f)).toEqual([SPAWN])
      }
    }
  })

  test("with no agy on this PATH, the rules an older setup added still go, and a settings file setup has no record of is only named", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow.push(SPAWN)
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    own(f, [...agyRules(), SPAWN])
    rmHarness(f, ".local/bin/agy")
    const { code, text } = setup(f, { write: true })
    expect(code).toBe(0)
    expect(text).toContain(`agy (not installed):\n  ! permissions: will remove ${SPAWN} from ~/.gemini/antigravity-cli/settings.json\n`)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...agyRules()])
    expect(owned(f)).toEqual(agyRules())
    settings.permissions.allow.push("mcp(*)")
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    rmSync(manifestFile(f.env))
    const named = setup(f, { write: true, hooks: false })
    expect(named.code).toBe(0)
    expect(named.text).toContain(`agy (not installed):\n  ! permissions: ~/.gemini/antigravity-cli/settings.json allows ${SPAWN} mcp(*) ${STRAY}${SPAWNS}\n`)
    expect(readJson(f.files.agySettings).permissions.allow).toContain(SPAWN)
  })

  test("with no agy on this PATH, a settings file setup cannot read is a note and stays as it is", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    rmHarness(f, ".local/bin/agy")
    for (const bytes of [Buffer.from("{x"), Buffer.from([0x7b, 0x22, 0x61, 0x22, 0x3a, 0x22, 0xff, 0x22, 0x7d])]) {
      writeFileSync(f.files.agySettings, bytes)
      const { code, text } = setup(f, { write: true })
      expect(code).toBe(0)
      expect(text).toContain("agy (not installed):\n  ! permissions: could not read agy settings in ~/.gemini/antigravity-cli/settings.json")
      expect(text).toContain("may still allow relay tools")
      expect(readFileSync(f.files.agySettings)).toEqual(bytes)
    }
  })

  test("a rules value in the manifest that is not a list of strings stops the run before anything changes", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const manifest = readJson(manifestFile(f.env))
    const before = snapshot(f.home)
    manifest.added.find((item: Added) => item.kind === "rules")!.rules = SPAWN
    writeFileSync(manifestFile(f.env), JSON.stringify(manifest, null, 2))
    expect(() => setup(f, { write: true })).toThrow(
      `${manifestFile(f.env)}, setup's list of what it added, is unreadable (its added key holds rules for ${f.files.agySettings} that are not a list of strings); fix or remove it`,
    )
    manifest.added.find((item: Added) => item.kind === "rules")!.rules = [SPAWN]
    manifest.added.push({ harness: "agy", kind: "rules", rules: 42 })
    writeFileSync(manifestFile(f.env), JSON.stringify(manifest, null, 2))
    expect(() => setup(f, { write: true })).toThrow(`(its added key holds rules for item ${manifest.added.length - 1} that are not a list of strings)`)
    const after = snapshot(f.home)
    delete after[manifestFile(f.env)]
    delete before[manifestFile(f.env)]
    expect(after).toEqual(before)
  })

  test("a rule the user adds between plan and apply stays theirs", () => {
    const f = fixture()
    const send = `mcp(${SERVER}/relay_send)`
    const base = fakeRun(f)
    const run = (argv: string[], cwd?: string) => {
      const result = base(argv, cwd)
      if (basename(argv[0]!) === "agy" && argv[2] === "add") {
        const settings = readJson(f.files.agySettings)
        settings.permissions.allow.push(send)
        writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
      }
      return result
    }
    const { code, text } = setup(f, { write: true, harness: "agy", hooks: false }, run)
    expect(code).toBe(0)
    expect(text).toContain(`add ${RULES} permissions.allow rules`)
    expect(readJson(f.files.agySettings).permissions.allow.filter((rule: string) => rule === send)).toHaveLength(1)
    expect(owned(f)).toEqual(agyRules().filter((rule) => rule !== send))
    expect(setup(f, { undo: true, write: true, harness: "agy", hooks: false }).text).toContain("permissions: keeps 1 relay tool rule in")
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", send])
  })

  test("a settings write that fails leaves the rule setup recorded, so the next run removes it", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: false }).code).toBe(0)
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow.push(SPAWN)
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    own(f, [...agyRules(), SPAWN])
    // a directory where the write puts its temporary file
    const blocker = join(dirname(f.files.agySettings), `.settings.json.tmp-${process.pid}`)
    mkdirSync(blocker)
    const { code, text } = setup(f, { write: true, harness: "agy", hooks: false })
    expect(code).toBe(1)
    expect(text).toContain("agy permissions: FAILED")
    expect(text).not.toContain("! agy permissions: removed")
    expect(readJson(f.files.agySettings).permissions.allow).toContain(SPAWN)
    expect(owned(f)).toEqual([...agyRules(), SPAWN])
    rmSync(blocker, { recursive: true })
    expect(setup(f, { write: true, harness: "agy", hooks: false }).code).toBe(0)
    expect(readJson(f.files.agySettings).permissions.allow).not.toContain(SPAWN)
    expect(owned(f)).toEqual(agyRules())
  })

  test("agy records additions before the settings write and recovers on retry or undo", () => {
    for (const retry of [false, true]) {
      const f = fixture()
      const before = readFileSync(f.files.agySettings)
      const blocker = join(dirname(f.files.agySettings), `.settings.json.tmp-${process.pid}`)
      mkdirSync(blocker)
      const options = { harness: "agy", write: true, hooks: false }
      expect(setup(f, options).code).toBe(1)
      expect(owned(f)).toEqual(agyRules())
      expect(readFileSync(f.files.agySettings)).toEqual(before)
      rmSync(blocker, { recursive: true })
      if (retry) {
        expect(setup(f, options).code).toBe(0)
        expect(owned(f)).toEqual(agyRules())
        expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...agyRules()])
      }
      expect(setup(f, { ...options, undo: true }).code).toBe(0)
      expect(readFileSync(f.files.agySettings)).toEqual(before)
      expect(existsSync(manifestFile(f.env))).toBe(false)
    }
  })

  test("agy retry keeps a user duplicate when a removal was interrupted before the final manifest write", () => {
    const f = fixture()
    const options = { harness: "agy", write: true, hooks: false }
    expect(setup(f, options).code).toBe(0)
    own(f, [...agyRules(), SPAWN])
    const file = f.files.agySettings
    const keep = [SPAWN, "command(git)", ...agyRules()]
    writeFileSync(file, JSON.stringify({ permissions: { allow: [...keep, SPAWN] } }))
    const blocker = join(dirname(file), `.settings.json.tmp-${process.pid}`)
    mkdirSync(blocker)
    expect(setup(f, options).code).toBe(1)
    rmSync(blocker, { recursive: true })
    writeFileSync(file, JSON.stringify({ permissions: { allow: keep } }))
    expect(setup(f, options).code).toBe(0)
    expect(readJson(file).permissions.allow).toEqual(keep)
    expect(owned(f)).toEqual(agyRules())
  })

  test("a failed manifest write prevents agy settings additions until a retry", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: false }).code).toBe(0)
    const last = agyRules().at(-1)!
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow = [...settings.permissions.allow.filter((rule: string) => rule !== last), SPAWN]
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    own(f, [...agyRules().slice(0, -1), SPAWN])
    const blocker = join(f.home, ".config", "scp", `.setup.json.tmp-${process.pid}`)
    mkdirSync(blocker)
    const { code, text } = setup(f, { write: true, harness: "agy", hooks: false })
    expect(code).toBe(1)
    expect(text).toContain("agy permissions: FAILED")
    expect(text).not.toContain("! agy permissions: removed")
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", ...agyRules().slice(0, -1), SPAWN])
    expect(owned(f)).toEqual([...agyRules().slice(0, -1), SPAWN])
    rmSync(blocker, { recursive: true })
    expect(setup(f, { write: true, harness: "agy", hooks: false }).code).toBe(0)
    expect(owned(f)).toEqual(agyRules())
    expect(setup(f, { undo: true, write: true, harness: "agy", hooks: false }).code).toBe(0)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)"])
  })

  test("setup removes as many copies of a rule as it recorded: an identical entry beyond those is the user's and named", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow = [SPAWN, ...settings.permissions.allow, SPAWN]
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    own(f, [...agyRules(), SPAWN])
    const { code, text } = setup(f, { write: true })
    expect(code).toBe(0)
    expect(text).toContain(`! agy permissions: removed ${SPAWN} from ~/.gemini/antigravity-cli/settings.json`)
    expect(text).toContain(`! permissions: ~/.gemini/antigravity-cli/settings.json allows ${SPAWN} ${STRAY}${SPAWNS}\n`)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual([SPAWN, "command(swarm)", ...agyRules()])
  })
})

const SPAWN = `mcp(${SERVER}/relay_spawn)`
const STRAY = "outside setup's allow list, which setup has no record of adding: remove what you did not add yourself"
const SPAWNS = " (relay_spawn lets agy run any command without a prompt)"

/** the manifest says setup added `rules` to agy's settings */
function own(f: Fixture, rules: string[]) {
  const manifest = readJson(manifestFile(f.env))
  manifest.added.find((item: Added) => item.kind === "rules")!.rules = rules
  writeFileSync(manifestFile(f.env), JSON.stringify(manifest, null, 2))
}

const owned = (f: Fixture) => readJson(manifestFile(f.env)).added.find((item: Added) => item.kind === "rules")?.rules

const OLD_RULES = ["relay_whoami", "relay_list", "relay_send", "relay_reply", "relay_inbox", "relay_ask", "relay_ask_wait", "relay_set_status"].map(
  (tool) => `mcp(${SERVER}/${tool})`,
)

describe("relay setup hooks options", () => {
  test("--block-stop-on-unread writes the holding stop hooks everywhere, and a rerun without it keeps them", () => {
    const f = fixture()
    expect(() => setup(f, { blockStop: true, hooks: false })).toThrow("--block-stop-on-unread goes with the hooks: not with --no-hooks or --undo")
    expect(() => setup(f, { blockStop: true, undo: true })).toThrow("--block-stop-on-unread goes with the hooks: not with --no-hooks or --undo")
    expect(setup(f, { write: true, hooks: true, blockStop: true }).code).toBe(0)
    const hooks = userHooks(f)
    expect(JSON.stringify(readJson(hooks.claude).hooks.Stop)).toContain("swarm hook claude --block-stop-on-unread")
    expect(JSON.stringify(readJson(hooks.codex).hooks.Stop)).toContain("swarm hook codex --block-stop-on-unread")
    expect(readFileSync(hooks.opencode, "utf8")).toBe(opencodePlugin({ blockStop: true }))
    expect(JSON.stringify(readJson(hooks.agy)[SERVER].Stop)).toContain("--block-stop-on-unread")
    expect(readJson(hooks.muse)).toEqual(musePlugin({ blockStop: true }))
    const before = snapshot(f.home)
    f.calls.length = 0
    const { code, text } = setup(f, { write: true, hooks: true })
    expect(code).toBe(0)
    expect(mutating(f)).toEqual([])
    expect(snapshot(f.home)).toEqual(before)
    expect(text).toContain("hooks: up to date in ~/.claude/settings.json (it keeps --block-stop-on-unread, which the file has)")
  })

  test("a plain hooks file switches to the holding stop only with the flag, and the plan says so", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: true }).code).toBe(0)
    const { text } = setup(f, { hooks: true, blockStop: true, harness: "claude" })
    expect(text).toContain("merge the swarm hooks into ~/.claude/settings.json, with --block-stop-on-unread")
  })

  test("SCP_TRANSPORT=cloud skips the hooks at plan time, marked !", () => {
    const f = fixture()
    const { code, text } = setup(f, { write: true, hooks: true }, fakeRun(f), undefined, { ...f.env, SCP_TRANSPORT: "cloud" })
    expect(code).toBe(1)
    expect(text).toContain("! the hooks report to the local broker, and SCP_TRANSPORT=cloud bypasses it: hooks are skipped")
    expect(existsSync(userHooks(f).claude)).toBe(false)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toBeDefined()
  })

  test("a project that already runs our Claude hooks is warned about", () => {
    const f = fixture()
    put(
      join(f.home, "work", ".claude", "settings.local.json"),
      JSON.stringify({ hooks: { Stop: [{ hooks: [{ type: "command", command: "swarm hook claude" }] }] } }),
      0o644,
    )
    expect(setup(f, { hooks: true, harness: "claude" }).text).toContain("hooks: warning, ~/work/.claude/settings.local.json already runs the swarm hooks")
  })

  test("hooks a grok-only run added are undone with claude's once claude is installed, and kept by a grok-only undo", () => {
    const f = fixture()
    rmHarness(f, ".local/bin/claude")
    expect(setup(f, { write: true, hooks: true, harness: "grok" }).code).toBe(0)
    put(join(f.home, ".local/bin/claude"), "#!/bin/sh\n", 0o755)
    expect(setup(f, { write: true, hooks: true, harness: "claude" }).code).toBe(0)
    const grok = setup(f, { undo: true, hooks: true, write: true, harness: "grok" })
    expect(grok.text).toContain("hooks: keeps the hooks in ~/.claude/settings.json, which Claude Code runs too; undo them with --harness claude")
    expect(JSON.stringify(readJson(userHooks(f).claude).hooks)).toContain("swarm hook claude")
    expect(setup(f, { undo: true, hooks: true, write: true, harness: "claude" }).code).toBe(0)
    expect(readJson(userHooks(f).claude).hooks).toEqual({})
    expect(existsSync(manifestFile(f.env))).toBe(false)
  })

  test("a Muse plugin whose hooks wait for review is not up to date: setup approves them", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: true, harness: "muse" }).code).toBe(0)
    const installed = readJson(f.files.museInstalled)
    installed.plugins[SERVER].reviewed = false
    writeFileSync(f.files.museInstalled, JSON.stringify(installed))
    const dry = setup(f, { hooks: true, harness: "muse" }).text
    expect(dry).toContain("hooks: approve the hooks of the swarm plugin ~/.config/scp/muse-plugin/.muse-plugin/plugin.json, which Muse holds for review")
    expect(dry).toContain(`$ muse plugins approve ${SERVER}`)
    f.calls.length = 0
    expect(setup(f, { write: true, hooks: true, harness: "muse" }).code).toBe(0)
    expect(mutating(f).map((argv) => argv.slice(1, 3).join(" "))).toEqual(["plugins approve"])
    expect(readJson(f.files.museInstalled).plugins[SERVER].reviewed).toBe(true)
    f.calls.length = 0
    expect(setup(f, { write: true, hooks: true, harness: "muse" }).code).toBe(0)
    expect(mutating(f)).toEqual([])
  })

  test("a Muse plugin recorded under another path to the same plugin directory is up to date", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: true, harness: "muse" }).code).toBe(0)
    const link = join(f.home, "plugin-link")
    symlinkSync(museDir(f), link)
    const installed = readJson(f.files.museInstalled)
    installed.plugins[SERVER].source.path = link
    writeFileSync(f.files.museInstalled, JSON.stringify(installed))
    f.calls.length = 0
    const { code, text } = setup(f, { write: true, hooks: true, harness: "muse" })
    expect(code).toBe(0)
    expect(mutating(f)).toEqual([])
    expect(text).toContain("muse hooks: installed (muse plugins list)")
  })

  test("a disabled Muse plugin is not up to date: setup enables it", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: true, harness: "muse" }).code).toBe(0)
    const installed = readJson(f.files.museInstalled)
    installed.plugins[SERVER].enabled = false
    writeFileSync(f.files.museInstalled, JSON.stringify(installed))
    const dry = setup(f, { hooks: true, harness: "muse" }).text
    expect(dry).toContain("hooks: enable the swarm plugin ~/.config/scp/muse-plugin/.muse-plugin/plugin.json, which Muse has disabled")
    expect(dry).toContain(`$ muse plugins enable ${SERVER}`)
    f.calls.length = 0
    const { code, text } = setup(f, { write: true, hooks: true, harness: "muse" })
    expect(code).toBe(0)
    expect(mutating(f).map((argv) => argv.slice(1, 3).join(" "))).toEqual(["plugins enable"])
    expect(readJson(f.files.museInstalled).plugins[SERVER].enabled).toBe(true)
    expect(text).toContain("muse hooks: installed (muse plugins list)")
  })

  test("an OpenCode plugin from an earlier swarm is still recognised as ours by --undo", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: true, harness: "opencode" }).code).toBe(0)
    const earlier = opencodePlugin().replace("const hook = async", "// an earlier version\nconst hook = async")
    writeFileSync(userHooks(f).opencode, earlier)
    expect(setup(f, { undo: true, hooks: true, write: true, harness: "opencode" }).code).toBe(0)
    expect(existsSync(userHooks(f).opencode)).toBe(false)
    expect(existsSync(manifestFile(f.env))).toBe(false)
  })

  test("grok without claude still gets the Claude Code hooks file it reads, and --undo takes them out", () => {
    const f = fixture()
    rmHarness(f, ".local/bin/claude")
    const { code, text } = setup(f, { write: true, hooks: true, harness: "grok" })
    expect(code).toBe(0)
    expect(text).toContain("merge the swarm hooks into ~/.claude/settings.json (Grok runs the Claude Code hooks; claude is not installed)")
    expect(JSON.stringify(readJson(userHooks(f).claude).hooks)).toContain("swarm hook claude")
    expect(text).toContain("grok hooks: in place in ~/.claude/settings.json")
    expect(setup(f, { undo: true, hooks: true, write: true, harness: "grok" }).code).toBe(0)
    expect(readJson(userHooks(f).claude).hooks).toEqual({})
  })
})

describe("Codex hook slots", () => {
  const options = { harness: "codex", write: true }
  const warning = "Codex will skip new or changed swarm hooks until reviewed."
  const action = 'Run `codex` interactively once and choose "Trust all and continue" at "Hooks need review" (or approve the swarm hooks in /hooks).'
  const other = { type: "command", command: "notify" }

  test("turning off hooks in Codex omits review from the plan and completed write", () => {
    const f = fixture()
    writeFileSync(f.files.codex, "[features]\nhooks = false\n")
    for (const write of [false, true]) {
      const { text, code } = setup(f, { ...options, write })
      expect(code).toBe(0)
      expect(text).toContain("SessionStart: new -> 0:0")
      expect(text).not.toContain(warning)
      expect(text).not.toContain(action)
      if (write) expect(text).toContain("codex hooks: done")
    }
  })

  test("a fresh plan and the completed write both name the hooks to review", () => {
    const f = fixture()
    const dry = setup(f, { harness: "codex" }).text
    expect(dry).toContain("SessionStart: new -> 0:0")
    const { text, code } = setup(f, options)
    expect(code).toBe(0)
    for (const output of [dry, text]) {
      expect(output).toContain(`${warning}\n      ${action}`)
      expect(output.split(action)).toHaveLength(2)
    }
    expect(dry.split(warning)).toHaveLength(2)
    expect(text.split(warning)).toHaveLength(3)
    expect(text.lastIndexOf(warning)).toBeGreaterThan(text.indexOf("codex hooks: done"))
  })

  for (const [name, before, reason] of [
    ["duplicate keys", Buffer.from('{"hooks":{"Stop":[],"\\u0053top":[]}}'), 'duplicate key "Stop"'],
    ["invalid UTF-8", Buffer.from('{"keep":"\xff"}', "latin1"), "it is not valid UTF-8, which reading it as text would change"],
    ["a lone surrogate", Buffer.from('{"keep":"\\uD800"}'), "it has a lone surrogate escape, which rewriting it here would change"],
  ] as const) {
    test(`setup skips ${name} in plan and write without a backup`, () => {
      const f = fixture()
      const file = userHooks(f).codex
      writeFileSync(file, before)
      for (const write of [false, true]) {
        const result = setup(f, { ...options, write })
        expect(result.code).toBe(write ? 1 : 0)
        expect(result.text).toContain(`hooks: skipped, ~/.codex/hooks.json is unreadable (${reason})`)
        expect(readFileSync(file)).toEqual(before)
        expect(readdirSync(dirname(file)).some((name) => name.startsWith("hooks.json.bak-"))).toBe(false)
      }
    })
  }

  test("cleaning up an obsolete launcher keeps all six current declarations at group 1", () => {
    const f = fixture()
    const file = userHooks(f).codex
    const entries = hookEntries("codex", { launcher: [f.swarm] })
    const old = hookEntries("codex", { launcher: ["/old/swarm"] })
    const hooks = Object.fromEntries(Object.entries(entries).map(([event, groups]) => [event, [{ ...old[event]![0], matcher: "*" }, ...groups]]))
    put(file, JSON.stringify({ hooks }), 0o644)
    const { text, code } = setup(f, options)
    expect(code).toBe(0)
    const after = readJson(file).hooks
    for (const [event, groups] of Object.entries(entries)) {
      expect(after[event][0]).toEqual({ hooks: [] })
      expect(JSON.stringify(after[event][1])).toBe(JSON.stringify(groups[0]))
      expect(text).toContain(`${event}: removed 0:0`)
    }
    expect(text).not.toContain("/hooks)")
    expect(text).not.toContain(warning)
    expect(setup(f, options).text).toContain("hooks: up to date")
  })

  test("manual work alone warns in the plan and fails verification", () => {
    const f = fixture()
    expect(setup(f, options).code).toBe(0)
    const file = userHooks(f).codex
    const config = readJson(file)
    config.hooks.Stop.push({ hooks: [...config.hooks.Stop[0].hooks, other] })
    const before = JSON.stringify(config)
    writeFileSync(file, before)
    const dry = setup(f, { harness: "codex" })
    expect(dry.text).toContain("! hooks: ~/.codex/hooks.json: Stop: manual review")
    expect(dry.text).not.toContain("everything is in place")
    expect(dry.text).toContain("nothing to change automatically")
    const result = setup(f, options)
    expect(result.code).toBe(1)
    expect(result.text).toContain("codex hooks: needs review in ~/.codex/hooks.json")
    expect(result.text).not.toContain(warning)
    expect(readFileSync(file, "utf8")).toBe(before)
  })

  test("verify catches a shared matcher left unchanged during a partial write", () => {
    const f = fixture()
    const file = userHooks(f).codex
    const shared = { matcher: "Bash", hooks: [other, ...hookEntries("codex", { launcher: [f.swarm] }).PostToolUse![0]!.hooks] }
    put(file, JSON.stringify({ hooks: { PostToolUse: [shared] } }), 0o644)
    const result = setup(f, options)
    expect(result.text).toContain("codex hooks: done")
    expect(result.text).toContain("codex hooks: needs review in ~/.codex/hooks.json")
    expect(result.code).toBe(1)
    expect(readJson(file).hooks.PostToolUse).toEqual([shared])
  })

  test("verify reads the installed command again after writing", () => {
    const f = fixture()
    const file = userHooks(f).codex
    const run = fakeRun(f)
    const result = setup(f, options, (argv, cwd) => {
      if (argv[2] === "list") {
        const config = readJson(file)
        config.hooks.Stop[0].hooks[0].command = "/old/swarm hook codex"
        writeFileSync(file, JSON.stringify(config))
      }
      return run(argv, cwd)
    })
    expect(result.code).toBe(1)
    expect(result.text).toContain("codex hooks: missing in ~/.codex/hooks.json")
  })

  test("lookalikes do not set stop flags or prevent recording setup for undo", () => {
    const f = fixture()
    const file = userHooks(f).codex
    const command = `swarm hook codex ${BLOCK_STOP}`
    const hooks = { Stop: [{ hooks: [{ type: "prompt", command }] }], Future: [{ hooks: [{ type: "command", command }] }] }
    put(file, JSON.stringify({ hooks }), 0o644)
    expect(setup(f, options).code).toBe(0)
    expect(readJson(file).hooks.Stop).toEqual([...hooks.Stop, ...hookEntries("codex", { launcher: [f.swarm] }).Stop!])
    expect(readJson(manifestFile(f.env)).added).toContainEqual({ kind: "hooks", harness: "codex", file })
    expect(setup(f, { ...options, undo: true }).code).toBe(0)
    expect(readJson(file).hooks).toEqual(hooks)
  })

  for (const gone of [true, false]) {
    test(`undo forgets a file ${gone ? "that is missing" : "without our hooks"} without writing it`, () => {
      const f = fixture()
      expect(setup(f, options).code).toBe(0)
      const file = userHooks(f).codex
      const before = JSON.stringify({ hooks: { Stop: [{ hooks: [other] }] } })
      if (gone) rmSync(file)
      else writeFileSync(file, before)
      const result = setup(f, { ...options, undo: true })
      expect(result.code).toBe(0)
      expect(result.text).toContain(`forget ~/.codex/hooks.json, which ${gone ? "is gone" : "has no swarm hooks left"}`)
      expect(existsSync(file) ? readFileSync(file, "utf8") : undefined).toBe(gone ? undefined : before)
      expect(existsSync(manifestFile(f.env))).toBe(false)
      expect(readdirSync(dirname(file)).some((name) => name.startsWith("hooks.json.bak-"))).toBe(false)
    })
  }

  test("undo keeps later foreign slots and records a mixed group for a retry", () => {
    const f = fixture()
    expect(setup(f, options).code).toBe(0)
    const file = userHooks(f).codex
    const config = readJson(file)
    config.hooks.Stop.push({ hooks: [other] })
    config.hooks.SessionStart[0].hooks.push(other)
    writeFileSync(file, JSON.stringify(config))
    const result = setup(f, { ...options, undo: true })
    expect(readJson(file).hooks).toEqual({ SessionStart: config.hooks.SessionStart, Stop: [{ hooks: [] }, { hooks: [other] }] })
    expect(result.text).toContain("SessionStart: manual review")
    expect(result.text).not.toContain(warning)
    expect(readJson(manifestFile(f.env)).added).toContainEqual({ kind: "hooks", harness: "codex", file })
  })

  test("setup refuses invalid bytes that decode to the planned replacement character", () => {
    const f = fixture()
    const file = userHooks(f).codex
    const changed = Buffer.from('{"keep":"\xff"}', "latin1")
    writeFileSync(file, changed.toString("utf8"))
    const run = fakeRun(f)
    const result = setup(f, options, (argv, cwd) => {
      if (argv[2] === "add") writeFileSync(file, changed)
      return run(argv, cwd)
    })
    expect(result.code).toBe(1)
    expect(result.text).toContain("hooks.json changed after planning")
    expect(readFileSync(file)).toEqual(changed)
    expect(readdirSync(dirname(file)).some((name) => name.startsWith("hooks.json.bak-"))).toBe(false)
  })

  for (const undo of [false, true]) {
    test(`${undo ? "undo" : "setup"} refuses a change since planning`, () => {
      const f = fixture()
      if (undo) expect(setup(f, options).code).toBe(0)
      const file = userHooks(f).codex
      const run = fakeRun(f)
      const result = setup(f, { ...options, undo }, (argv, cwd) => {
        if (argv[2] === (undo ? "remove" : "add")) put(file, '{"changed":true}', 0o644)
        return run(argv, cwd)
      })
      expect(result.code).toBe(1)
      expect(result.text).toContain("hooks.json changed after planning")
      expect(readFileSync(file, "utf8")).toBe('{"changed":true}')
      expect(readdirSync(dirname(file)).some((name) => name.startsWith("hooks.json.bak-"))).toBe(false)
    })
  }
})

describe("relay setup installs hooks by default", () => {
  test("a plain run installs the hooks, --no-hooks mounts the MCP shim only, and --block-stop-on-unread needs no --hooks", () => {
    const f = fixture()
    const bare = setup(f, { write: true, hooks: false })
    expect(bare.code).toBe(0)
    expect(bare.text).toContain("hooks: not installed (--no-hooks); only the MCP shim is mounted")
    for (const file of Object.values(userHooks(f))) expect(existsSync(file)).toBe(false)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toBeDefined()
    const { code, text } = setup(f, { write: true })
    expect(code).toBe(0)
    expect(readJson(userHooks(f).claude).hooks).toEqual(hookEntries("claude", { launcher: [f.swarm] }))
    expect(readJson(userHooks(f).codex).hooks).toEqual(hookEntries("codex", { launcher: [f.swarm] }))
    expect(readFileSync(userHooks(f).opencode, "utf8")).toBe(opencodePlugin())
    expect(readJson(userHooks(f).muse)).toEqual(musePlugin())
    expect(text).toContain("swarm from each harness's PATH for the others (~/bin/swarm here)")
    expect(setup(f, { blockStop: true, harness: "claude" }).text).toContain(`merge the swarm hooks into ~/.claude/settings.json, with ${BLOCK_STOP}`)
  })

  test("--undo takes the hooks out too, unless --no-hooks", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    expect(setup(f, { undo: true, write: true, hooks: false }).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toBeUndefined()
    expect(JSON.stringify(readJson(userHooks(f).claude).hooks)).toContain("swarm hook claude")
    expect(setup(f, { undo: true, write: true }).code).toBe(0)
    expect(readJson(userHooks(f).claude).hooks).toEqual({})
    expect(existsSync(userHooks(f).opencode)).toBe(false)
  })

  test("a stop hook from an earlier swarm without its status line is rewritten with one, which the harness shows while the stop waits", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    for (const harness of ["claude", "codex"] as const) {
      const [stop] = hookEntries(harness, { launcher: [f.swarm] }).Stop![0]!.hooks
      expect(stop!.statusMessage).toBe("waiting for worker messages (swarm)")
      const { statusMessage: _, ...earlier } = stop!
      put(
        userHooks(f)[harness],
        `${JSON.stringify({ hooks: { ...hookEntries(harness, { launcher: [f.swarm] }), Stop: [{ hooks: [earlier] }] } }, null, 2)}\n`,
        0o644,
      )
    }
    expect(setup(f).text).toContain("hooks: merge the swarm hooks into ~/.claude/settings.json")
    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(userHooks(f).claude).hooks.Stop).toEqual(hookEntries("claude", { launcher: [f.swarm] }).Stop)
    expect(readJson(userHooks(f).codex).hooks.Stop).toEqual(hookEntries("codex", { launcher: [f.swarm] }).Stop)
  })

  test("hooks with a background stop from an earlier swarm are outdated and rewritten with a foreground one", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const background = (harness: "claude" | "codex") => ({
      ...hookEntries(harness, { launcher: [f.swarm] }),
      Stop: [{ hooks: [{ type: "command", command: `swarm hook ${harness}`, timeout: 5, async: true }] }],
    })
    put(userHooks(f).claude, `${JSON.stringify({ hooks: background("claude") }, null, 2)}\n`, 0o644)
    put(userHooks(f).codex, `${JSON.stringify({ hooks: background("codex") }, null, 2)}\n`, 0o644)
    const muse = musePlugin() as { capabilities: { hooks: Record<string, unknown>[] } }
    muse.capabilities.hooks = muse.capabilities.hooks.map((hook) => (hook.event === "Stop" ? { ...hook, async: true } : hook))
    put(userHooks(f).muse, `${JSON.stringify(muse, null, 2)}\n`, 0o644)
    const dry = setup(f).text
    expect(dry).toContain("hooks: merge the swarm hooks into ~/.claude/settings.json")
    expect(dry).toContain("hooks: merge the swarm hooks into ~/.codex/hooks.json")
    expect(dry).toContain("hooks: write the swarm plugin ~/.config/scp/muse-plugin/.muse-plugin/plugin.json")
    const { code, text } = setup(f, { write: true })
    expect(code).toBe(0)
    expect(readJson(userHooks(f).claude).hooks.Stop).toEqual(hookEntries("claude", { launcher: [f.swarm] }).Stop)
    expect(readJson(userHooks(f).codex).hooks.Stop).toEqual(hookEntries("codex", { launcher: [f.swarm] }).Stop)
    expect(readJson(userHooks(f).muse)).toEqual(musePlugin())
    expect(text).toContain("claude hooks: in place in ~/.claude/settings.json")
    expect(text).toContain("muse hooks: installed (muse plugins list)")
  })

  test("hooks from an earlier swarm with 5 s timeouts are outdated, recognized as ours and rewritten in place", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const earlier = (value: unknown): unknown =>
      Array.isArray(value)
        ? value.map(earlier)
        : typeof value === "object" && value !== null
          ? Object.fromEntries(
              Object.entries(value).map(([key, v]) => [key, key === "timeout" && v === 10 ? 5 : key === "timeoutMs" && v === 10_000 ? 5000 : earlier(v)]),
            )
          : value
    for (const harness of ["claude", "codex"] as const) {
      const old = earlier({ hooks: hookEntries(harness, { launcher: [f.swarm] }) })
      expect(JSON.stringify(old)).toContain('"timeout":5,')
      put(userHooks(f)[harness], `${JSON.stringify(old, null, 2)}\n`, 0o644)
    }
    const muse = earlier(musePlugin())
    expect(JSON.stringify(muse)).toContain('"timeoutMs":5000')
    put(userHooks(f).muse, `${JSON.stringify(muse, null, 2)}\n`, 0o644)
    const dry = setup(f).text
    expect(dry).toContain("hooks: merge the swarm hooks into ~/.claude/settings.json")
    expect(dry).toContain("hooks: merge the swarm hooks into ~/.codex/hooks.json")
    expect(dry).toContain("hooks: write the swarm plugin ~/.config/scp/muse-plugin/.muse-plugin/plugin.json")
    expect(setup(f, { write: true }).code).toBe(0)
    for (const harness of ["claude", "codex"] as const) expect(readJson(userHooks(f)[harness]).hooks).toEqual(hookEntries(harness, { launcher: [f.swarm] }))
    expect(readJson(userHooks(f).muse)).toEqual(musePlugin())
    expect(setup(f).text).not.toContain("hooks: merge the swarm hooks")
  })

  test("the CLI flags: --no-hooks, --hooks kept as a no-op, both refused together", () => {
    expect(parseSetupArgs([])).toEqual({})
    expect(parseSetupArgs(["--hooks", "--write"])).toEqual({ write: true })
    expect(parseSetupArgs(["--no-hooks", "--undo"])).toEqual({ hooks: false, undo: true })
    expect(parseSetupArgs(["--block-stop-on-unread"])).toEqual({ blockStop: true })
    expect(() => parseSetupArgs(["--hooks", "--no-hooks"])).toThrow("--hooks and --no-hooks")
    expect(() => parseSetupArgs(["--nope"])).toThrow()
    expect(parseSetupArgs(["--help"])).toBe("help")
  })
})

describe("relay setup symlinks", () => {
  test("a dangling symlink is written through when its directory exists, and refused otherwise or for a CLI-edited file", () => {
    const f = fixture()
    const real = join(f.home, "dotfiles", "muse.json")
    mkdirSync(dirname(real), { recursive: true })
    Bun.spawnSync(["rm", f.files.muse])
    symlinkSync(real, f.files.muse)
    expect(setup(f, { write: true, harness: "muse" }).code).toBe(0)
    expect(readJson(real).mcpServers[SERVER].command).toBe(f.swarm)
    expect(readFileSync(f.files.muse, "utf8")).toBe(readFileSync(real, "utf8"))

    Bun.spawnSync(["rm", f.files.agySettings])
    symlinkSync(join(f.home, "nowhere", "settings.json"), f.files.agySettings)
    Bun.spawnSync(["rm", f.files.claude])
    symlinkSync(join(f.home, "dotfiles", "claude.json"), f.files.claude)
    const { code, text } = setup(f, { write: true })
    expect(code).toBe(1)
    expect(text).toContain(
      "! permissions: skipped, ~/.gemini/antigravity-cli/settings.json is a symlink to ~/nowhere/settings.json, whose directory does not exist",
    )
    expect(text).toContain(
      "! mcp: skipped, ~/.claude.json is a symlink to ~/dotfiles/claude.json, which does not exist, and the harness CLI would replace the link",
    )
    expect(f.calls.some((argv) => basename(argv[0]!) === "claude" && argv[2] === "add")).toBe(false)
    expect(existsSync(join(f.home, "nowhere"))).toBe(false)
  })
})

describe("relay setup verify", () => {
  const f = fixture()
  const reply =
    (code: number, output: string, timedOut = false) =>
    () => ({ code, output, timedOut })
  const expected = (harness: "codex" | "grok" | "agy" | "claude" | "opencode") => ["swarm", "mcp", "--harness", harness]

  test("a listing timeout checks the requested entry on disk, including Claude's user config", () => {
    const g = fixture()
    const timeout = reply(124, "late", true)
    const check = () => verifyMount("opencode", "opencode", g.env, timeout, expected("opencode"))
    const prefix = "failed: opencode mcp list did not answer within 60 s, so setup could not confirm the entry; scp is"
    const home = process.platform === "win32" ? g.home : "~"
    const opencode = join(home, ".config", "opencode", "opencode.json")
    const claude = join(home, ".claude.json")
    const missing = { ok: false, line: `${prefix} not in ${opencode}` }
    expect(check()).toEqual(missing)
    lived(g)
    expect(check()).toEqual({ ok: false, line: `${prefix} written in ${opencode}, check it later with: opencode mcp list` })
    expect(verifyMount("claude", "claude", g.env, timeout, expected("claude"))).toEqual({
      ok: false,
      line: `failed: claude mcp get scp did not answer within 60 s, so setup could not confirm the entry; scp is written in ${claude}, check it later with: claude mcp get scp`,
    })
    writeFileSync(g.files.opencode, '{"mcp":{"scp":{"command":["other"]}}}')
    expect(check()).toEqual(missing)
    writeFileSync(g.files.opencode, "{")
    expect(check()).toEqual(missing)
  })

  test("exit 124, undo and a listing printed before timeout keep their results", () => {
    const check = (run: ReturnType<typeof reply>) => verifyMount("codex", "codex", f.env, run, expected("codex"))
    expect(check(reply(124, "late"))).toEqual({ ok: false, line: "failed: codex mcp list does not list scp (exit 124: late)" })
    expect(verifyMount("codex", "codex", f.env, reply(124, "late", true))).toEqual({ ok: false, line: "unknown: codex mcp list exited 124: late" })
    expect(check(reply(124, "scp swarm mcp --harness codex\n", true))).toEqual({
      ok: true,
      line: "configured (codex mcp list lists it; codex does not start servers to check them)",
    })
  })

  test("a sleeping OpenCode listing fails setup after the mount is written", () => {
    assertListingTimeout("exec /bin/sleep 30")
  })

  test("a listing that exits zero on TERM still times out", () => {
    assertListingTimeout("trap 'exit 0' TERM; /bin/sleep 1; exit 1")
  })

  function assertListingTimeout(script: string) {
    const g = fixture()
    put(g.swarm, "#!/bin/sh\necho swarm mcp\n", 0o755)
    put(join(g.home, "bin/opencode"), `#!/bin/sh\n${script}\n`, 0o755)
    const lines: string[] = []
    const code = relaySetup(
      { write: true, harness: "opencode", hooks: false },
      { env: { ...g.env, SCP_NATIVE: "0" }, cwd: g.home, out: (line) => lines.push(line), verifyTimeoutMs: 500 },
    )
    expect(code).toBe(1)
    expect(lines).toContain(
      "  opencode: failed: opencode mcp list did not answer within 60 s, so setup could not confirm the entry; scp is written in ~/.config/opencode/opencode.json, check it later with: opencode mcp list",
    )
  }

  test("Claude and OpenCode count only a connected server running the mounted command; captured real outputs", () => {
    const connected = `${SERVER}:\n  Scope: User config (available in all your projects)\n  Status: ✔ Connected\n  Type: stdio\n  Command: swarm\n  Args: mcp --harness claude\n`
    expect(verifyMount("claude", "claude", f.env, reply(0, connected), expected("claude")).ok).toBe(true)
    expect(verifyMount("claude", "claude", f.env, reply(0, connected.replace("✔ Connected", "✘ Failed to connect")), expected("claude")).ok).toBe(false)
    expect(verifyMount("claude", "claude", f.env, reply(0, connected.replace("✔ Connected", "✔ Disconnected")), expected("claude")).ok).toBe(false)
    expect(verifyMount("claude", "claude", f.env, reply(0, connected.replace("Command: swarm", "Command: /old/swarm")), expected("claude")).line).toContain(
      "it runs /old/swarm mcp --harness claude, not swarm mcp --harness claude",
    )
    expect(verifyMount("claude", "claude", f.env, reply(0, connected.replace("Args: mcp --harness claude", "Args: mcp")), expected("claude")).ok).toBe(false)
    expect(verifyMount("claude", "claude", f.env, reply(0, `${SERVER}:\n  Status: ✔ Connected\n`), expected("claude")).ok).toBe(false)
    expect(
      verifyMount("claude", "claude", f.env, reply(1, `No MCP server named "${SERVER}". Run \`claude mcp add\` to add one.\n`), expected("claude")).ok,
    ).toBe(false)
    const opencode = `\x1b[0m\n┌  MCP Servers\n│\n●  ✓ ${SERVER} \x1b[90mconnected\n│      swarm mcp --harness opencode\n│\n└  1 server(s)\n`
    const config = readJson(f.files.opencode)
    writeFileSync(f.files.opencode, JSON.stringify({ ...config, mcp: { [SERVER]: { type: "local", command: expected("opencode"), enabled: true } } }))
    expect(verifyMount("opencode", "opencode", f.env, reply(0, opencode), expected("opencode")).ok).toBe(true)
    expect(
      verifyMount(
        "opencode",
        "opencode",
        f.env,
        reply(0, opencode.replace(`✓ ${SERVER} \x1b[90mconnected`, `✗ ${SERVER} \x1b[90mfailed`)),
        expected("opencode"),
      ).ok,
    ).toBe(false)
    writeFileSync(
      f.files.opencode,
      JSON.stringify({ ...config, mcp: { [SERVER]: { type: "remote", url: "https://relay.example/mcp", command: expected("opencode"), enabled: true } } }),
    )
    expect(verifyMount("opencode", "opencode", f.env, reply(0, opencode), expected("opencode")).line).toContain(
      `failed: the scp in ${f.files.opencode} is not this local one`,
    )
    writeFileSync(f.files.opencode, JSON.stringify(config))
  })

  test("Muse counts only a local, enabled entry running the mounted command", () => {
    const g = fixture()
    const argv = ["swarm", "mcp", "--harness", "muse"]
    const entry = (extra: Record<string, unknown>) =>
      writeFileSync(
        g.files.muse,
        JSON.stringify({ schema_version: 1, mcpServers: { [SERVER]: { type: "stdio", command: "swarm", args: argv.slice(1), ...extra } } }),
      )
    entry({})
    expect(verifyMount("muse", "muse", g.env, reply(0, ""), argv).ok).toBe(true)
    entry({ type: "http", url: "https://relay.example/mcp" })
    expect(verifyMount("muse", "muse", g.env, reply(0, ""), argv).ok).toBe(false)
    entry({ enabled: false })
    expect(verifyMount("muse", "muse", g.env, reply(0, ""), argv).ok).toBe(false)
  })

  test("Codex, Grok and agy listings must show the mounted command, enabled", () => {
    const codex = `Name         Command  Args                        Env  Cwd  Status   Auth\n${SERVER}  swarm    mcp --harness codex  -    -    enabled  Unsupported\nother        foo      -                           -    -    enabled  Unsupported\n`
    expect(verifyMount("codex", "codex", f.env, reply(0, codex), expected("codex")).ok).toBe(true)
    expect(
      verifyMount("codex", "codex", f.env, reply(0, codex.replace("enabled  Unsupported\nother", "disabled  Unsupported\nother")), expected("codex")).ok,
    ).toBe(false)
    expect(verifyMount("codex", "codex", f.env, reply(0, codex.replace("--harness codex", "--harness claude ")), expected("codex")).ok).toBe(false)
    expect(verifyMount("grok", "grok", f.env, reply(0, `  ${SERVER}: swarm mcp --harness grok\n`), expected("grok")).ok).toBe(true)
    expect(verifyMount("grok", "grok", f.env, reply(0, `  ${SERVER}: /old/swarm mcp --harness grok\n`), expected("grok")).ok).toBe(false)
    expect(
      verifyMount(
        "agy",
        "agy",
        f.env,
        reply(0, `NAME         TYPE   STATUS   COMMAND/URL\n${SERVER}  stdio  enabled  swarm mcp --harness agy\n`),
        expected("agy"),
      ).ok,
    ).toBe(true)
  })

  test("after an undo, only a clean listing counts as removed", () => {
    expect(verifyMount("claude", "claude", f.env, reply(1, `No MCP server named "${SERVER}". Run \`claude mcp add\` to add one.\n`)).ok).toBe(true)
    expect(verifyMount("claude", "claude", f.env, reply(124, "")).ok).toBe(false)
    expect(verifyMount("agy", "agy", f.env, reply(0, "No MCP servers configured.\n")).ok).toBe(true)
    expect(verifyMount("codex", "codex", f.env, reply(124, "")).ok).toBe(false)
    expect(verifyMount("grok", "grok", f.env, reply(0, `  ${SERVER}: swarm mcp --harness grok\n`)).ok).toBe(false)
  })

  test("the Muse plugin counts only from setup's directory at the manifest's hash, enabled; captured real list output", () => {
    const manifest = `${JSON.stringify(musePlugin(), null, 2)}\n`
    const listing = (record: Record<string, unknown>) =>
      JSON.stringify({
        plugins: [
          {
            record: {
              id: SERVER,
              enabled: true,
              trust: "user-local",
              source: { provenance: "native-local", path: "/p" },
              manifest_sha256: sha(manifest),
              ...record,
            },
            warning: "third-party plugin: hooks require review before activation",
          },
        ],
      })
    expect(verifyMusePlugin("muse", "/p", reply(0, listing({})), manifest).ok).toBe(true)
    expect(verifyMusePlugin("muse", "/p", reply(0, listing({ manifest_sha256: "sha256:00" })), manifest).ok).toBe(false)
    expect(verifyMusePlugin("muse", "/p", reply(0, listing({ enabled: false })), manifest).ok).toBe(false)
    expect(verifyMusePlugin("muse", "/elsewhere", reply(0, listing({})), manifest).ok).toBe(false)
    expect(verifyMusePlugin("muse", "/p", reply(0, '{\n  "plugins": []\n}\n')).ok).toBe(true)
    expect(verifyMusePlugin("muse", "/p", reply(2, "error: boom\n")).ok).toBe(false)
  })

  test("the harness CLIs use the supplied environment and verify from a neutral directory", () => {
    const g = fixture()
    const bin = join(g.home, "fakebin")
    put(
      join(bin, "claude"),
      `#!/bin/sh\npwd >> "${g.home}/claude-cwd"\nprintf '%s\\n' "$HOME" "$PATH" "$XDG_CONFIG_HOME" "$CODEX_HOME" > "${g.home}/claude-env"\nif [ "$2" = get ]; then printf '${SERVER}:\\n  Status: \\342\\234\\224 Connected\\n  Command: ${g.swarm}\\n  Args: mcp --harness claude --channels\\n'; exit 0; fi\nexit 0\n`,
      0o755,
    )
    put(g.swarm, `#!/bin/sh\nprintf '${HELP.replaceAll("\n", "\\n")}'\n`, 0o755)
    const lines: string[] = []
    const which = (name: string) => (name === "swarm" ? g.swarm : name === "claude" ? join(bin, "claude") : undefined)
    const code = relaySetup({ write: true, harness: "claude" }, { env: g.env, cwd: join(g.home, "work"), out: (line) => lines.push(line), which })
    expect(lines.join("\n")).toContain("claude: mounted (claude mcp get scp: Status: ✔ Connected)")
    expect(code).toBe(0)
    expect(readFileSync(join(g.home, "claude-env"), "utf8").trim().split("\n")).toEqual([g.env.HOME!, g.env.PATH!, g.env.XDG_CONFIG_HOME!, g.env.CODEX_HOME!])
    const cwds = readFileSync(join(g.home, "claude-cwd"), "utf8").trim().split("\n")
    expect(cwds.at(-1)).toEndWith("/relay-setup-check")
    expect(cwds.at(-1)).not.toContain(g.home)
    expect(existsSync(dirname(cwds.at(-1)!))).toBe(false)
  })
})

describe("relay setup failures and leftovers", () => {
  test("a failed Claude add after the remove puts the previous mount back", () => {
    const f = fixture()
    const old = { type: "stdio", command: "/old/swarm", args: ["mcp"], env: { KEEP: "me" } }
    const claude = readJson(f.files.claude)
    claude.mcpServers[SERVER] = old
    writeFileSync(f.files.claude, JSON.stringify(claude))
    const fake = fakeRun(f)
    let adds = 0
    const run = (argv: string[], cwd?: string) =>
      basename(argv[0]!) === "claude" && argv[2] === "add-json" && adds++ === 0 ? { code: 1, output: "config is locked\n", timedOut: false } : fake(argv, cwd)
    const { code, text } = setup(f, { write: true, harness: "claude" }, run)
    expect(code).toBe(1)
    expect(text).toContain("claude mcp: FAILED, claude mcp add-json exited 1: config is locked; the previous mount is back")
    expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual(old)
  })

  test("a harness CLI that rewrites a file and then fails still leaves the original mode", () => {
    const f = fixture()
    const fake = fakeRun(f)
    const run = (argv: string[], cwd?: string) => {
      if (basename(argv[0]!) === "agy" && argv[2] === "add") {
        fake(argv, cwd)
        return { code: 2, output: "agy: crashed after writing\n", timedOut: false }
      }
      return fake(argv, cwd)
    }
    expect(setup(f, { write: true, harness: "agy" }, run).code).toBe(1)
    expect(mode(f.files.agy)).toBe(0o600)
  })

  test("a harness CLI that adds the mount and then fails still records it, so a rerun and --undo own it", () => {
    const f = fixture()
    const fake = fakeRun(f)
    const run = (argv: string[], cwd?: string) => {
      if (basename(argv[0]!) === "agy" && argv[2] === "add") {
        fake(argv, cwd)
        return { code: 2, output: "agy: crashed after writing\n", timedOut: false }
      }
      return fake(argv, cwd)
    }
    const { text } = setup(f, { write: true, harness: "agy" }, run)
    expect(text).toContain("agy mcp: FAILED, agy mcp add exited 2: agy: crashed after writing; the mount it wrote is recorded, so --undo removes it")
    expect(readJson(manifestFile(f.env)).added).toContainEqual({ harness: "agy", kind: "mcp", file: f.files.agy })
    expect(setup(f, { harness: "agy" }).text).toContain("everything is in place; nothing to do")
    expect(setup(f, { undo: true, write: true, harness: "agy" }).code).toBe(0)
    expect(readJson(f.files.agy).mcpServers).toEqual({})
  })

  test("a failed muse plugins install still records the plugin it wrote, so --undo removes it", () => {
    const f = fixture()
    const fake = fakeRun(f)
    const run = (argv: string[], cwd?: string) => {
      if (basename(argv[0]!) === "muse" && argv[2] === "install") {
        fake(argv, cwd)
        return { code: 1, output: "error: half installed\n", timedOut: false }
      }
      return fake(argv, cwd)
    }
    const { code, text } = setup(f, { write: true, hooks: true, harness: "muse" }, run)
    expect(code).toBe(1)
    expect(text).toContain("muse hooks: FAILED, muse plugins install exited 1: error: half installed; the plugin it wrote is recorded, so --undo removes it")
    expect(readJson(manifestFile(f.env)).added).toContainEqual({ harness: "muse", kind: "hooks", file: userHooks(f).muse })
    expect(setup(f, { undo: true, hooks: true, write: true, harness: "muse" }).code).toBe(0)
    expect(existsSync(userHooks(f).muse)).toBe(false)
    expect(readJson(f.files.museInstalled).plugins).toEqual({})
  })

  test("an unreadable hooks path is a ! problem for that harness, and the others are still set up and undone", () => {
    const f = fixture()
    renameSync(f.files.kimiConfig, `${f.files.kimiConfig}.old`)
    mkdirSync(f.files.kimiConfig)
    mkdirSync(userHooks(f).claude, { recursive: true })
    mkdirSync(dirname(userHooks(f).codex), { recursive: true })
    symlinkSync(userHooks(f).codex, userHooks(f).codex)
    const { code, text } = setup(f, { write: true, hooks: true })
    expect(code).toBe(1)
    expect(text).toMatch(/claude:\n(.*\n)*? {2}! hooks: skipped, ~\/\.claude\/settings\.json is unreadable/)
    expect(text).toContain("! hooks: skipped, ~/.codex/hooks.json: too many levels of symlinks")
    expect(text).toContain("! hooks: skipped, ~/.kimi-code/config.toml is unreadable (EISDIR: illegal operation on a directory, read)")
    expect(readFileSync(userHooks(f).opencode, "utf8")).toBe(opencodePlugin())
    expect(readJson(f.files.claude).mcpServers[SERVER]).toBeDefined()
    expect(() => setup(f, { undo: true, hooks: true })).not.toThrow()
  })

  test("--undo keeps agy rules it never adds, and reports mounts it cannot remove for an uninstalled harness", () => {
    const f = fixture()
    expect(setup(f, { write: true, hooks: false }).code).toBe(0)
    const settings = readJson(f.files.agySettings)
    settings.permissions.allow.push("mcp(scp/relay_future_tool)")
    writeFileSync(f.files.agySettings, JSON.stringify(settings, null, 2))
    rmHarness(f, ".local/bin/codex")
    rmHarness(f, ".local/bin/muse")
    const { code, text } = setup(f, { undo: true, write: true, hooks: false })
    expect(code).toBe(1)
    expect(readJson(f.files.agySettings).permissions.allow).toEqual(["command(swarm)", "mcp(scp/relay_future_tool)"])
    expect(text).toContain("codex (not installed):\n  ! mcp: ~/.codex/config.toml still mounts scp, and codex is not installed to remove it; remove it by hand")
    expect(readJson(f.files.muse).mcpServers).toEqual({})
    expect(readJson(manifestFile(f.env)).added).toEqual([{ harness: "codex", kind: "mcp", file: f.files.codex }])
  })

  test("an unreadable manifest stops the run before anything is planned", () => {
    const f = fixture()
    put(manifestFile(f.env), "{ nope", 0o600)
    expect(() => setup(f, { undo: true })).toThrow("setup's list of what it added, is unreadable")
  })
})

function rmHarness(f: Fixture, rel: string) {
  Bun.spawnSync(["rm", join(f.home, rel)])
}

describe("relay setup for desktop apps", () => {
  test("an nvm swarm mounts and hooks as absolute node plus its script, rewriting bare swarm entries and keeping every other entry", () => {
    const f = fixture()
    lived(f)
    const bin = join(f.home, ".nvm/versions/node/v22.13.0/bin")
    let script = join(f.home, ".nvm/versions/node/v22.13.0/lib/node_modules/@scp-dev/cli/dist/cli.js")
    put(join(bin, "node"), "#!/bin/sh\n", 0o755)
    put(script, "#!/usr/bin/env node\n", 0o755)
    symlinkSync(script, join(bin, "swarm"))
    script = realpathSync(script)
    const other = { type: "command", command: "notify-tool --done", timeout: 3 }
    const bare = (harness: string) => ({ ...hookEntries(harness as "codex"), Stop: [{ hooks: [other] }, ...hookEntries(harness as "codex").Stop!] })
    put(userHooks(f).codex, `${JSON.stringify({ hooks: bare("codex") }, null, 2)}\n`, 0o644)
    put(userHooks(f).claude, `${JSON.stringify({ model: "x", hooks: bare("claude") }, null, 2)}\n`, 0o644)
    const which = (name: string) => (name === "swarm" ? join(bin, "swarm") : undefined)
    const { code, text } = setup(f, { write: true, harness: "codex" }, fakeRun(f), which)
    expect(code).toBe(0)
    expect(text).toContain("mounts run: ~/.nvm/versions/node/v22.13.0/bin/node ")
    expect(text).toContain("dist/cli.js (swarm on PATH, by its real path, run by ~/.nvm/versions/node/v22.13.0/bin/node")
    const codex = Bun.TOML.parse(readFileSync(f.files.codex, "utf8")) as FixtureConfig
    expect([codex.mcp_servers[SERVER].command, ...codex.mcp_servers[SERVER].args]).toEqual([join(bin, "node"), script, "mcp", "--harness", "codex"])
    expect(codex.mcp_servers[SERVER].env).toEqual({ SCP_NAME: "cx-secret-name" })
    expect(codex.mcp_servers.other).toEqual({ command: "foo" })
    const hooks = readJson(userHooks(f).codex).hooks
    expect(hooks).toEqual(mergeHooksFor("codex", [join(bin, "node"), script], other))
    expect(JSON.stringify(hooks)).not.toContain('"swarm hook')
    expect(readdirSync(dirname(userHooks(f).codex)).some((name) => name.startsWith("hooks.json.bak-"))).toBe(true)
    const claude = setup(f, { write: true, harness: "claude" }, fakeRun(f), which)
    expect(claude.code).toBe(0)
    const settings = readJson(userHooks(f).claude)
    expect(settings.model).toBe("x")
    expect(settings.hooks).toEqual(mergeHooksFor("claude", [join(bin, "node"), script], other))
    expect(readJson(f.files.claude).mcpServers.other).toEqual({ type: "stdio", command: "x", args: [] })
    expect(setup(f, { write: true, harness: "codex" }, fakeRun(f), which).text).toContain("hooks: up to date in ~/.codex/hooks.json")
  })

  test("--undo removes the absolute hooks it wrote and keeps the others", () => {
    const f = fixture()
    const fake = fakeRun(f)
    let run = fake
    if (process.platform === "win32") {
      const codex = join(f.home, ".local/bin/codex")
      const exe = `${codex}.EXE`
      renameSync(codex, exe)
      run = (argv, cwd) => fake(argv[0] === exe ? [codex, ...argv.slice(1)] : argv, cwd)
    }
    const bin = join(f.home, "node-bin")
    const script = join(f.home, "unusual path/cli.js")
    put(join(bin, "node"), "#!/bin/sh\n", 0o755)
    put(script, "#!/usr/bin/env node\n", 0o755)
    symlinkSync(script, join(bin, "swarm"))
    const other = { type: "command", command: "notify-tool --done", timeout: 3 }
    put(userHooks(f).codex, `${JSON.stringify({ hooks: { Stop: [{ hooks: [other] }] } }, null, 2)}\n`, 0o644)
    const which = (name: string) => (name === "swarm" ? join(bin, "swarm") : undefined)
    expect(setup(f, { write: true, harness: "codex" }, run, which).code).toBe(0)
    const prefix = [join(bin, "node"), realpathSync(script)].map(shellQuote).join(" ")
    expect(hasOurHooks(userHooks(f).codex, [prefix])).toBe(true)
    expect(setup(f, { write: true, harness: "codex" }, run, which).text).toContain("hooks: up to date")
    expect(setup(f, { write: true, undo: true, harness: "codex" }, run, which).code).toBe(0)
    expect(readJson(userHooks(f).codex).hooks).toEqual({ Stop: [{ hooks: [other] }] })
  })
})

test("a hook of another tool's cli.js is never taken for ours", () => {
  const foreign = { type: "command", command: "/opt/node /home/u/other/cli/dist/cli.js hook claude --mine" }
  const merged = mergeHooks({ hooks: { Stop: [{ hooks: [foreign] }] } }, hookEntries("claude", { launcher: ["/opt/node", "/x/@scp-dev/cli/dist/cli.js"] }))
  expect((merged.hooks as FixtureConfig).Stop[0]).toEqual({ hooks: [foreign] })
  expect(mergeHooks(merged, {})).toEqual({ hooks: { Stop: [{ hooks: [foreign] }] } })
})

function mergeHooksFor(harness: "claude" | "codex", launch: string[], other: Record<string, unknown>) {
  const entries = hookEntries(harness, { launcher: launch })
  return { ...entries, Stop: [{ hooks: [other] }, ...entries.Stop!] }
}

test("hook ownership matches only a launcher at the start of the command", () => {
  const f = fixture()
  const file = join(f.home, "ownership.json")
  for (const command of [
    "swarm hook claude",
    "/a/b/swarm hook codex --push-wait 600",
    "/swarm hook claude",
    "'/a b/swarm' hook claude",
    "'/a b/node' '/x y/@scp-dev/cli/dist/cli.js' hook claude --cowork-only",
    "/bin/node /work/packages/cli/dist/cli.js hook codex",
    `${shellQuote("/a'b/node")} ${shellQuote("/x'y/@scp-dev/cli/dist/cli.js")} hook claude`,
  ]) {
    const settings = { hooks: { Stop: [{ hooks: [{ type: "command", command }] }] } }
    put(file, JSON.stringify(settings), 0o600)
    expect(hasOurHooks(file)).toBe(true)
    expect(mergeHooks(settings, {})).toEqual({ hooks: {} })
  }
  for (const command of [
    'notify-send "swarm hook done"',
    "echo x; swarm hook",
    "/home/u/other/cli/dist/cli.js hook claude",
    "/opt/node /home/u/other/cli/dist/cli.js hook claude",
    "echo /x/@scp-dev/cli/dist/cli.js hook claude",
    "echo '/bin/swarm' hook claude",
    "/a/swarm-other hook claude",
    "/bin/not-node /x/@scp-dev/cli/dist/cli.js hook claude",
  ]) {
    const settings = { hooks: { Stop: [{ hooks: [{ type: "command", command }] }] } }
    put(file, JSON.stringify(settings), 0o600)
    expect(hasOurHooks(file)).toBe(false)
    expect(mergeHooks(settings, {})).toEqual(settings)
  }
  const prefix = ["/a b/node", "/opt/scp/cli.js"].map(shellQuote).join(" ")
  const settings = { hooks: { Stop: [{ hooks: [{ type: "command", command: `${prefix} hook claude` }] }] } }
  put(file, JSON.stringify(settings), 0o600)
  expect(hasOurHooks(file)).toBe(false)
  expect(hasOurHooks(file, [prefix])).toBe(true)
  expect(mergeHooks(settings, {}, [prefix])).toEqual({ hooks: {} })
  expect(mergeHooks(settings, {}, [`${prefix}-other`])).toEqual(settings)
})

describe("native setup hooks", () => {
  function native(f: Fixture, version = "0.0.0", path = join(f.home, "native", "scp-hook")) {
    put(path, `#!/bin/sh\nprintf 'scp-hook ${version}\\n'\n`, 0o755)
    f.env.SCP_HOOK_BIN = path
    return path
  }

  test("matching binary prefixes every harness command", () => {
    const f = fixture()
    const bin = native(f)
    setup(f, { write: true })
    const claude = readFileSync(join(f.home, ".claude/settings.json"), "utf8")
    expect(claude).toContain(`${bin} ${f.swarm} hook claude`)
    expect(readFileSync(join(f.home, ".codex/hooks.json"), "utf8")).toContain(`${bin} ${f.swarm} hook codex`)
    expect(readFileSync(join(f.home, ".gemini/config/hooks.json"), "utf8")).toContain(`${bin} swarm hook agy`)
    expect(readFileSync(join(f.home, ".config/scp/muse-plugin/.muse-plugin/plugin.json"), "utf8")).toContain(bin)
    expect(readFileSync(join(f.home, ".config/opencode/plugin/scp.ts"), "utf8")).toContain(bin)
  })

  test("wrong version and missing binaries fall back or fail when required", () => {
    const f = fixture()
    native(f, "9.9.9")
    expect(setup(f).text).not.toContain(`${f.env.SCP_HOOK_BIN} ${f.swarm} hook`)
    expect(() => setup(f, { engine: "native" })).toThrow("Native hook client")
    f.env.SCP_HOOK_BIN = join(f.home, "missing")
    expect(() => setup(f, { engine: "native" })).toThrow("Native hook client")
    expect(setup(f).code).toBe(0)
  })

  test("ts flag and environment bypass matching native binary", () => {
    for (const env of [false, true]) {
      const f = fixture()
      native(f)
      if (env) f.env.SCP_ENGINE = "ts"
      setup(f, { write: true, ...(env ? {} : { engine: "ts" as const }) })
      expect(readFileSync(join(f.home, ".claude/settings.json"), "utf8")).not.toContain(f.env.SCP_HOOK_BIN!)
    }
    expect(parseSetupArgs(["--engine", "native"])).toEqual({ engine: "native" })
    expect(() => parseSetupArgs(["--engine", "bad"])).toThrow("--engine")
  })

  test("upgrade replaces stale native paths and preserves unrelated commands", () => {
    const f = fixture()
    native(f)
    setup(f, { write: true })
    const file = join(f.home, ".claude/settings.json")
    const previous = readFileSync(file, "utf8")
    const bin = native(f, "0.0.0", join(f.home, "upgraded", "scp-hook"))
    setup(f, { write: true })
    const current = readFileSync(file, "utf8")
    expect(current).not.toBe(previous)
    expect(current).toContain(bin)
    expect(current).not.toContain(join(f.home, "native", "scp-hook"))
    const commands = ["swarm hook claude", "/old/swarm hook codex", "'/old space/swarm' hook claude", "/old/node /old/@scp-dev/cli/dist/cli.js hook claude"]
    for (const launch of commands) {
      for (const prefix of ["", "/old/scp-hook ", "'/old space/scp-hook' "]) {
        const config = { hooks: { Stop: [{ hooks: [{ command: prefix + launch }] }] } }
        expect(mergeHooks(config, {})).toEqual({ hooks: {} })
      }
    }
    expect(mergeHooks({ hooks: { Stop: [{ hooks: [{ command: "echo /old/scp-hook swarm hook claude" }] }] } }, {})).toHaveProperty("hooks.Stop")
    for (const native of ["/old/scp-hook", "/old space/scp-hook", "/old/custom-client"])
      for (const launcher of [undefined, ["/old/swarm"], ["/old space/node", "/old/@scp-dev/cli/dist/cli.js"]]) {
        const command = hookCommand({ native, ...(launcher ? { launcher } : {}) }, ["hook", "claude", BLOCK_STOP])
        expect(mergeHooks({ hooks: { Stop: [{ hooks: [{ command }] }] } }, {})).toEqual({ hooks: {} })
      }
    const custom = hookCommand({ native: "/old/x", launcher: ["/opt/node", "/opt/scp/cli.js"] }, ["hook", "claude"])
    expect(mergeHooks({ hooks: { Stop: [{ hooks: [{ command: custom }] }] } }, {}, ["/opt/node /opt/scp/cli.js"])).toEqual({ hooks: {} })
    expect(mergeHooks({ hooks: { Stop: [{ hooks: [{ command: "[ -x /a ] && exec /b swarm hook claude" }] }] } }, {})).toHaveProperty("hooks.Stop")
  })

  test.each(["native", "na tive's"])(
    "every hook runs the CLI through the harness's own shell once the native client in ~/%s is gone, and setup then names it",
    (dir) => {
      const f = fixture()
      const bin = native(f, "0.0.0", join(f.home, dir, "scp-hook"))
      const ran = join(f.home, "ran")
      put(f.swarm, `#!/bin/sh\nprintf '%s ' "$@" >> ${shellQuote(ran)}\necho >> ${shellQuote(ran)}\n/bin/cat > /dev/null\n`, 0o755)
      put(bin, `#!/bin/sh\nif [ "$1" = --version ]; then printf 'scp-hook 0.0.0\\n'; exit 0; fi\nprintf 'native ' >> ${shellQuote(ran)}\nexec "$@"\n`, 0o755)
      expect(setup(f, { write: true }).code).toBe(0)
      expect(setup(f, { write: true }).text).toContain("everything is in place; nothing to do")
      const hooks = userHooks(f)
      const claude = readJson(hooks.claude).hooks.UserPromptSubmit[0].hooks[0].command as string
      const codex = readJson(hooks.codex).hooks.Stop[0].hooks[0].command as string
      const agy = readJson(hooks.agy).scp.PreInvocation[0].command as string
      const muse = readJson(join(f.home, ".config/scp/muse-plugin/.muse-plugin/plugin.json")).capabilities.hooks[1].command as string[]
      const kimi = (kimiHooks(readFileSync(f.files.kimiConfig, "utf8"))[1] as { command: string }).command
      const shells = ["/bin/sh", ...["/bin/bash", "/bin/zsh"].filter((shell) => existsSync(shell))]
      const env = f.env
      const runAll = () => {
        for (const shell of shells)
          for (const command of [claude, codex, agy, kimi]) expect(spawnSync(shell, ["-c", command], { input: "{}", env }).status).toBe(0)
        expect(spawnSync(muse[0]!, muse.slice(1), { input: "{}", env }).status).toBe(0)
        const lines = readFileSync(ran, "utf8").split("\n").filter(Boolean)
        writeFileSync(ran, "")
        return lines
      }
      const present = runAll()
      expect(present).toHaveLength(shells.length * 4 + 1)
      expect(present.every((line) => line.startsWith("native "))).toBe(true)
      renameSync(bin, `${bin}.moved`)
      const gone = runAll()
      expect(gone).toEqual([
        ...shells.flatMap(() => ["hook claude ", "hook codex --push-wait 600 ", "hook agy PreInvocation ", "hook kimi "]),
        "hook muse UserPromptSubmit ",
      ])
      expect(goneHookClients(f.env, join(f.home, "work")).map((client) => [client.harness, client.guarded])).toEqual([
        ["claude", true],
        ["codex", true],
        ["opencode", true],
        ["agy", true],
        ["muse", true],
        ["kimi", true],
      ])
      const plan = setup(f).text
      expect(plan).toContain(`~/.claude/settings.json runs the native hook client ~/${dir}/scp-hook, which is gone: its hooks run through Node`)
      expect(plan).toContain("merge the swarm hooks into ~/.claude/settings.json")
      expect(setup(f, { write: true }).code).toBe(0)
      expect(readFileSync(hooks.claude, "utf8")).not.toContain(bin)
      expect(goneHookClients(f.env, join(f.home, "work"))).toEqual([])
    },
    30_000,
  )

  test("a native client's own exit status stands and the fallback does not run after it", () => {
    const f = fixture()
    const bin = native(f)
    const ran = join(f.home, "ran")
    put(f.swarm, `#!/bin/sh\necho cli >> ${shellQuote(ran)}\n`, 0o755)
    put(bin, `#!/bin/sh\nif [ "$1" = --version ]; then printf 'scp-hook 0.0.0\\n'; exit 0; fi\necho native >> ${shellQuote(ran)}\nexit 3\n`, 0o755)
    expect(setup(f, { write: true }).code).toBe(0)
    const command = readJson(userHooks(f).claude).hooks.Stop[0].hooks[0].command as string
    for (const shell of ["/bin/sh", ...["/bin/bash", "/bin/zsh"].filter((path) => existsSync(path))])
      expect(spawnSync(shell, ["-c", command], { input: "{}", env: f.env }).status).toBe(3)
    expect(new Set(readFileSync(ran, "utf8").trim().split("\n"))).toEqual(new Set(["native"]))
  })

  test("undo removes the guarded hooks and keeps the hooks of others", () => {
    const f = fixture()
    native(f)
    expect(setup(f, { write: true }).code).toBe(0)
    const file = userHooks(f).claude
    const settings = readJson(file)
    const unrelated = [
      { type: "command", command: "[ -x /opt/lint ] && exec /opt/lint || exec true" },
      { type: "command", command: "notify-send done" },
    ]
    settings.hooks.Stop.push({ hooks: unrelated })
    writeFileSync(file, JSON.stringify(settings, null, 2))
    expect(setup(f, { undo: true, hooks: true, write: true }).code).toBe(0)
    expect(readJson(file).hooks).toEqual({ Stop: [{ hooks: unrelated }] })
  })

  test("only the hook commands setup writes count as running a native client", () => {
    const f = fixture()
    const file = userHooks(f).claude
    const commands = [
      "[ -x /gone/lint ] && /gone/lint",
      "[ -x /gone/lint ] && exec /gone/lint || exec true",
      "[ -x /gone/scp-hook ] && exec /gone/scp-hook swarm hook claude || exec /other swarm hook claude",
      "[ -x /gone/scp-hook ] && exec /gone/other swarm hook claude || exec swarm hook claude",
      "/gone/scp-hook --version",
      "echo /gone/scp-hook swarm hook claude",
    ]
    put(file, JSON.stringify({ hooks: { Stop: [{ hooks: commands.map((command) => ({ type: "command", command })) }] } }), 0o600)
    const muse = join(f.home, ".config/scp/muse-plugin/.muse-plugin/plugin.json")
    put(muse, JSON.stringify({ capabilities: { hooks: [{ command: ["/bin/sh", "-c", "exit 0", "/gone/scp-hook", "swarm", "hook", "muse", "Stop"] }] } }), 0o644)
    expect(goneHookClients(f.env, join(f.home, "work"))).toEqual([])
  })

  test("a hooks file that runs a gone native client without the fallback is named as failing", () => {
    const f = fixture()
    const file = userHooks(f).claude
    put(
      file,
      JSON.stringify({ hooks: { Stop: [{ hooks: [{ type: "command", command: `${join(f.home, "gone", "scp-hook")} ${f.swarm} hook claude` }] }] } }),
      0o600,
    )
    expect(goneHookClients(f.env, join(f.home, "work"))).toEqual([{ harness: "claude", file, bin: join(f.home, "gone", "scp-hook"), guarded: false }])
    expect(setup(f).text).toContain(`~/.claude/settings.json runs every claude hook through ~/gone/scp-hook, which is gone: those hooks fail`)
  })

  test("the OpenCode plugin and the Muse manifest check the native client before each hook", () => {
    const plugin = opencodePlugin({ native: "/n/scp-hook" })
    expect(plugin).toContain('const NATIVE = "/n/scp-hook"')
    expect(plugin).toContain('return [NATIVE, "swarm"]')
    expect(plugin.match(/\.\.\.launch\(\), "hook", "opencode"/g)).toHaveLength(2)
    expect(() => new Bun.Transpiler({ loader: "ts" }).transformSync(plugin)).not.toThrow()
    expect(opencodePlugin()).not.toContain("NATIVE")
    const stop = (musePlugin({ native: "/n/scp-hook" }).capabilities as { hooks: { event: string; command: string[] }[] }).hooks.find(
      (h) => h.event === "Stop",
    )!
    expect(stop.command.slice(0, 2)).toEqual(["/bin/sh", "-c"])
    expect(stop.command.slice(3)).toEqual(["/n/scp-hook", "swarm", "hook", "muse", "Stop", "--push-wait", "600"])
  })
})

describe("native MCP mounts", () => {
  function nativeSwarm(f: Fixture, version = "0.0.0", path = join(f.home, "native", "swarm")) {
    put(path, `#!/bin/sh\nprintf 'swarm ${version}\\n'\n`, 0o755)
    return path
  }
  const nativeEnv = (f: Fixture, bin: string) => ({ ...f.env, SCP_NATIVE: "1", SCP_SWARM_BIN: bin })
  const codexEntry = (f: Fixture) => (Bun.TOML.parse(readFileSync(f.files.codex, "utf8")) as FixtureConfig).mcp_servers[SERVER]
  const grokEntry = (f: Fixture) => (Bun.TOML.parse(readFileSync(f.files.grok, "utf8")) as FixtureConfig).mcp_servers[SERVER]

  test("under SCP_NATIVE=1 every harness mounts the native swarm's mcp directly, told to start the CLI, and a rerun changes nothing", () => {
    const f = fixture()
    const bin = nativeSwarm(f)
    const env = nativeEnv(f, bin)
    const vars = { SCP_NATIVE: "1", SCP_SWARM_BIN: bin, SCP_CLI_ARGV: JSON.stringify([f.swarm]) }
    const dry = setup(f, {}, fakeRun(f), undefined, env).text
    expect(dry).toContain(`native MCP: the mounts run ~/native/swarm mcp directly (SCP_NATIVE=1, version 0.0.0)`)
    expect(dry).toContain(`$ codex mcp add --env SCP_NATIVE=<kept> --env SCP_SWARM_BIN=<kept> --env SCP_CLI_ARGV=<kept> scp -- ${bin} mcp --harness codex`)
    expect(dry).not.toContain("SCP_CLI_ARGV=[")
    const { code, text } = setup(f, { write: true }, fakeRun(f), undefined, env)
    expect(code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({ type: "stdio", command: bin, args: ["mcp", "--harness", "claude", "--channels"], env: vars })
    expect(codexEntry(f)).toEqual({ command: bin, args: ["mcp", "--harness", "codex"], env: vars })
    expect(grokEntry(f)).toEqual({ command: bin, args: ["mcp", "--harness", "grok"], env: vars })
    expect(readJson(f.files.opencode).mcp[SERVER]).toEqual({ type: "local", command: [bin, "mcp", "--harness", "opencode"], enabled: true, environment: vars })
    expect(readJson(f.files.muse).mcpServers[SERVER]).toEqual({ type: "stdio", command: bin, args: ["mcp", "--harness", "muse"], mode: "optional", env: vars })
    expect(readJson(f.files.agy).mcpServers[SERVER]).toEqual({ args: ["mcp", "--harness", "agy"], command: bin, disabled: false, env: vars })
    expect(text).toContain("claude: mounted (claude mcp get scp: Status: ✔ Connected)")
    expect(text).toContain("muse: configured in ~/.config/muse/settings.json")
    f.calls.length = 0
    expect(setup(f, { write: true }, fakeRun(f), undefined, env).text).toContain("everything is in place; nothing to do")
    expect(mutating(f)).toEqual([])
  })

  test("under SCP_NATIVE=mcp the mounts run the native swarm's mcp and keep the mode, so the broker they start is the TypeScript one", () => {
    const f = fixture()
    const bin = nativeSwarm(f)
    const env = { ...nativeEnv(f, bin), SCP_NATIVE: "mcp" }
    const vars = { SCP_NATIVE: "mcp", SCP_SWARM_BIN: bin, SCP_CLI_ARGV: JSON.stringify([f.swarm]) }
    const dry = setup(f, {}, fakeRun(f), undefined, env).text
    expect(dry).toContain(
      `native MCP: the mounts run ~/native/swarm mcp directly (SCP_NATIVE=mcp, version 0.0.0), told to start swarm as above and the TypeScript broker`,
    )
    expect(setup(f, { write: true }, fakeRun(f), undefined, env).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({ type: "stdio", command: bin, args: ["mcp", "--harness", "claude", "--channels"], env: vars })
    expect(codexEntry(f)).toEqual({ command: bin, args: ["mcp", "--harness", "codex"], env: vars })
    expect(readJson(f.files.opencode).mcp[SERVER].environment).toEqual(vars)
    expect(mountEngines(f.env).map(({ harness, engine, mode }) => `${harness} ${engine} ${mode}`)).toEqual(
      SETUP_HARNESSES.map((harness) => `${harness} native mcp`),
    )
    f.calls.length = 0
    expect(setup(f, { write: true }, fakeRun(f), undefined, env).text).toContain("everything is in place; nothing to do")
    expect(mutating(f)).toEqual([])

    expect(setup(f, { write: true }, fakeRun(f), undefined, nativeEnv(f, bin)).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER].env).toEqual({ ...vars, SCP_NATIVE: "1" })
    expect(codexEntry(f).env).toEqual({ ...vars, SCP_NATIVE: "1" })
    expect(mountEngines(f.env).every((mount) => mount.engine === "native" && mount.mode === "all")).toBe(true)

    expect(setup(f, { write: true }, fakeRun(f), undefined, env).code).toBe(0)
    expect(setup(f, { write: true }).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({
      type: "stdio",
      command: f.swarm,
      args: ["mcp", "--harness", "claude", "--channels"],
      env: {},
    })
    expect(codexEntry(f)).toEqual({ command: f.swarm, args: ["mcp", "--harness", "codex"] })
    expect(mountEngines(f.env).every((mount) => mount.engine === "node" && mount.mode === "off")).toBe(true)
  })

  test("unset, a matching native swarm is mounted as under SCP_NATIVE=1, saying it is the default", () => {
    const f = fixture()
    const bin = nativeSwarm(f)
    const env = { ...f.env, SCP_SWARM_BIN: bin }
    const vars = { SCP_NATIVE: "1", SCP_SWARM_BIN: bin, SCP_CLI_ARGV: JSON.stringify([f.swarm]) }
    const dry = setup(f, {}, fakeRun(f), undefined, env).text
    expect(dry).toContain(
      "native MCP: the mounts run ~/native/swarm mcp directly (the default, SCP_NATIVE=0 opts out, version 0.0.0), told to start swarm as above and the native broker",
    )
    expect(setup(f, { write: true }, fakeRun(f), undefined, env).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({ type: "stdio", command: bin, args: ["mcp", "--harness", "claude", "--channels"], env: vars })
    expect(codexEntry(f)).toEqual({ command: bin, args: ["mcp", "--harness", "codex"], env: vars })
    expect(mountEngines(f.env).every((mount) => mount.engine === "native" && mount.mode === "all")).toBe(true)
    f.calls.length = 0
    expect(setup(f, { write: true }, fakeRun(f), undefined, nativeEnv(f, bin)).text).toContain("everything is in place; nothing to do")
    expect(mutating(f)).toEqual([])
  })

  test("unset, a missing or mismatched native swarm leaves the node mounts without a word, as SCP_NATIVE=0 does", () => {
    for (const bin of [(f: Fixture) => nativeSwarm(f, "9.9.9"), (f: Fixture) => join(f.home, "missing", "swarm")]) {
      const f = fixture()
      const quiet = setup(f, { write: true }, fakeRun(f), undefined, { ...f.env, SCP_SWARM_BIN: bin(f) })
      expect(quiet.code).toBe(0)
      expect(quiet.text).not.toContain("native")
      expect(quiet.text).not.toContain("SCP_NATIVE")
      expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({
        type: "stdio",
        command: f.swarm,
        args: ["mcp", "--harness", "claude", "--channels"],
        env: {},
      })
      expect(codexEntry(f)).toEqual({ command: f.swarm, args: ["mcp", "--harness", "codex"] })
      const hooks = readFileSync(join(f.home, ".claude", "settings.json"), "utf8")
      expect(hooks).toContain(`${f.swarm} hook claude`)
      expect(hooks).not.toContain("[ -x")
      const g = fixture()
      expect(setup(g, { write: true }, fakeRun(g), undefined, { ...g.env, SCP_NATIVE: "0" }).text.replaceAll(g.home, "<home>")).toBe(
        quiet.text.replaceAll(f.home, "<home>"),
      )
    }
  })

  test("with SCP_NATIVE=0 a native mount goes back to the node one, dropping only the native variables", () => {
    const f = fixture()
    lived(f)
    const bin = nativeSwarm(f)
    expect(setup(f, { write: true }, fakeRun(f), undefined, { ...f.env, SCP_SWARM_BIN: bin }).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER].env).toMatchObject({ SCP_NAME: "cc-secret-name", SCP_NATIVE: "1" })
    expect(setup(f, { write: true }, fakeRun(f), undefined, { ...f.env, SCP_NATIVE: "0", SCP_SWARM_BIN: bin }).code).toBe(0)
    const claude = readJson(f.files.claude).mcpServers[SERVER]
    expect([claude.command, claude.env]).toEqual([f.swarm, { SCP_NAME: "cc-secret-name" }])
    expect(codexEntry(f)).toEqual({ command: f.swarm, args: ["mcp", "--harness", "codex"], env: { SCP_NAME: "cx-secret-name" } })
    expect(readJson(f.files.opencode).mcp[SERVER].environment).toEqual({ SCP_NAME: "oc-secret-name" })
    expect(readJson(f.files.muse).mcpServers[SERVER]).toMatchObject({ command: f.swarm, env: { A: "b" } })
    expect(readJson(f.files.agy).mcpServers[SERVER]).toEqual({ args: ["mcp", "--harness", "agy"], command: f.swarm, disabled: false })
    expect(setup(f, {}, fakeRun(f), undefined, { ...f.env, SCP_NATIVE: "0", SCP_SWARM_BIN: bin }).text).toContain("everything is in place; nothing to do")
  })

  test("under SCP_NATIVE=mcp a kept mount that says SCP_NATIVE=1 gets mcp, also without a native swarm", () => {
    const f = fixture()
    expect(setup(f, { write: true }).code).toBe(0)
    const config = readJson(f.files.claude)
    config.mcpServers[SERVER].env = { A: "b", SCP_NATIVE: "1" }
    writeFileSync(f.files.claude, JSON.stringify(config))
    const env = { ...f.env, SCP_NATIVE: "mcp", SCP_SWARM_BIN: join(f.home, "missing", "swarm") }
    expect(setup(f, { write: true, harness: "claude" }, fakeRun(f), undefined, env).code).toBe(0)
    expect(readJson(f.files.claude).mcpServers[SERVER]).toMatchObject({ command: f.swarm, env: { A: "b", SCP_NATIVE: "mcp" } })
    expect(setup(f, { harness: "claude" }, fakeRun(f), undefined, env).text).toContain("mcp: up to date")
    expect(setup(f, { harness: "claude" }).text).toContain("mcp: up to date")
  })

  test("status reads a hand-written native mount by its SCP_NATIVE, and skips an unreadable config", () => {
    const f = fixture()
    writeFileSync(f.files.codex, `[mcp_servers.${SERVER}]\ncommand = "/opt/swarm"\nargs = ["mcp"]\n\n[mcp_servers.${SERVER}.env]\nSCP_NATIVE = "mcp"\n`)
    writeFileSync(f.files.claude, "{ not json")
    expect(mountEngines(f.env).find((mount) => mount.harness === "codex")).toEqual({ harness: "codex", engine: "native", mode: "mcp" })
    expect(mountEngines(f.env).some((mount) => mount.harness === "claude")).toBe(false)
  })

  test("without SCP_NATIVE an entry's own SCP_CLI_ARGV or SCP_NATIVE is kept, as before", () => {
    const f = fixture()
    writeFileSync(
      f.files.codex,
      `${readFileSync(f.files.codex, "utf8")}\n[mcp_servers.${SERVER}]\ncommand = "/old/swarm"\nargs = ["mcp"]\n\n[mcp_servers.${SERVER}.env]\nSCP_CLI_ARGV = "[]"\n`,
    )
    expect(setup(f, { write: true }).code).toBe(0)
    expect(codexEntry(f)).toEqual({ command: f.swarm, args: ["mcp", "--harness", "codex"], env: { SCP_CLI_ARGV: "[]" } })
  })

  test("a missing or mismatched native swarm leaves the node mounts, with a note", () => {
    for (const bin of [(f: Fixture) => nativeSwarm(f, "9.9.9"), (f: Fixture) => join(f.home, "missing", "swarm")]) {
      const f = fixture()
      const { code, text } = setup(f, { write: true }, fakeRun(f), undefined, nativeEnv(f, bin(f)))
      expect(code).toBe(0)
      expect(text).toContain(
        "! SCP_NATIVE=1 but no native swarm 0.0.0 (install the native package for this platform or set SCP_SWARM_BIN): the mounts run swarm mcp through node",
      )
      expect(readJson(f.files.claude).mcpServers[SERVER]).toEqual({
        type: "stdio",
        command: f.swarm,
        args: ["mcp", "--harness", "claude", "--channels"],
        env: {},
      })
      expect(codexEntry(f)).toEqual({ command: f.swarm, args: ["mcp", "--harness", "codex"] })
    }
  })

  test("a native swarm that moved is re-pointed by the next setup", () => {
    const f = fixture()
    const first = nativeSwarm(f)
    expect(setup(f, { write: true }, fakeRun(f), undefined, nativeEnv(f, first)).code).toBe(0)
    const moved = nativeSwarm(f, "0.0.0", join(f.home, "upgraded", "swarm"))
    const { text } = setup(f, { write: true }, fakeRun(f), undefined, nativeEnv(f, moved))
    expect(text).toContain("update scp (now: ~/native/swarm mcp --harness claude --channels) in ~/.claude.json")
    expect(readJson(f.files.claude).mcpServers[SERVER]).toMatchObject({ command: moved, env: { SCP_SWARM_BIN: moved } })
    expect(codexEntry(f).command).toBe(moved)
  })
})
