import { afterEach, expect, test } from "bun:test"
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { freshHandles } from "./handles"
import { codeHandles, configDir, type Env, joinMode } from "./relay"
import { parseSetupArgs, relaySetup, type SetupOptions, setupSettings } from "./setup"
import fixture from "./testing/fixtures/handles.json" with { type: "json" }
import { UP_SETUP } from "./up"

const roots: string[] = []
afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { force: true, recursive: true })
})

function put(path: string, text = "") {
  mkdirSync(dirname(path), { recursive: true })
  writeFileSync(path, text)
}

function machine() {
  const home = mkdtempSync(join(tmpdir(), "scp-handles-"))
  roots.push(home)
  const env: Env = { HOME: home, XDG_CONFIG_HOME: join(home, "config"), XDG_STATE_HOME: join(home, "state"), SCP_DIR: join(home, "custom"), SCP_NATIVE: "0" }
  const config = join(configDir(env), "config.json")
  const policyDir = join(home, "account", ".config", "scp")
  const setup = (options: SetupOptions = { write: true }) => {
    const lines: string[] = []
    const result = relaySetup(
      { engine: "ts", harness: "claude", hooks: false, ...options },
      {
        env,
        cwd: home,
        policyDir,
        out: (line) => lines.push(line),
        which: (name) => (name === "swarm" ? join(home, "swarm") : undefined),
        t3: () => undefined,
        run: () => ({ code: 0, output: "swarm mcp", timedOut: false }),
      },
    )
    expect(result).toBe(0)
    return lines.join("\n")
  }
  const up = (token = false) => {
    const lines: string[] = []
    setupSettings(env, { token }, (line) => lines.push(line), policyDir)
    return lines
  }
  return { home, env, config, policyDir, setup, up }
}

test("only handles set to code in a readable owned file selects codes", () => {
  const { config, env } = machine()
  expect(codeHandles({})).toBe(false)
  expect(codeHandles(env)).toBe(false)
  for (const { text, mode } of fixture.config) {
    put(config, text)
    expect(codeHandles(env)).toBe(mode === "code")
  }
  if (process.getuid && process.getuid() !== 0) {
    put(config, '{"handles":"code"}')
    chmodSync(config, 0)
    expect(codeHandles(env)).toBe(false)
  }
  rmSync(config)
  mkdirSync(config)
  expect(codeHandles(env)).toBe(false)
  rmSync(config, { recursive: true })
  put(`${config}.target`, '{"handles":"code"}')
  symlinkSync(`${config}.target`, config)
  // Windows has no O_NOFOLLOW, so the reader follows the link there.
  expect(codeHandles(env)).toBe(process.platform === "win32")
})

test("fresh rule and up before login agree on CI and --token", () => {
  for (const { found, token, ci, mode } of fixture.fresh) {
    expect(mode).toBe(freshHandles({ found, token, ci }))
    if (found.length) continue
    const { env, config, up, setup } = machine()
    env.CI = ci
    env.SCP_TOKEN = "from-environment"
    const lines = up(token)
    expect(lines).toHaveLength(1)
    expect(lines[0]).toContain(mode === "code" ? "--handles folder --write" : "--handles code --write")
    expect(setup(UP_SETUP)).not.toContain("--handles")
    expect(existsSync(config)).toBe(mode === "code")
    expect(codeHandles(env)).toBe(mode === "code")
  }
})

test("each installation file alone keeps the existing setup output and leaves the config untouched", () => {
  const baseline = machine()
  const original = '{ "join": "manual" }\n'
  put(baseline.config, original)
  const expected = (home: string) =>
    [
      "swarm setup: applying",
      "hooks: not installed (--no-hooks); only the MCP shim is mounted",
      `mounts run: ${process.platform === "win32" ? `'${join(home, "swarm")}'` : "~/swarm"} (swarm on PATH, by that path, so a harness started without your PATH finds it)`,
      "found: none",
      "not installed: claude",
      "",
      "everything is in place; nothing to do",
      "",
      "verify:",
    ].join("\n")
  expect(baseline.setup()).toBe(expected(baseline.home))
  expect(readFileSync(baseline.config, "utf8")).toBe(original)
  const files = ["setup.json", "claude-version", "policy.json", "wakers.json", "runners.json"]
  for (const dir of ["custom", "state/scp", ".local/state/scp", "config/scp", "account/.config/scp"]) {
    const names = dir === "config/scp" ? files : dir.startsWith("account") ? files.slice(2) : ["relay.db", ...files]
    for (const file of names) {
      const { home, config, setup, up, env } = machine()
      put(join(home, dir, file), file === "setup.json" ? '{"added":[]}' : "")
      expect(up()).toEqual([])
      expect(setup()).toBe(expected(home))
      expect(codeHandles(env)).toBe(false)
      expect(existsSync(config)).toBe(false)
    }
  }
})

test("a stat error, dangling config symlink or explicit runners file counts as evidence", () => {
  const { config, env, home, up } = machine()
  env.SCP_RUNNERS_FILE = join(home, "custom-runners")
  put(env.SCP_RUNNERS_FILE)
  expect(up()).toEqual([])
  delete env.SCP_RUNNERS_FILE
  const state = env.SCP_DIR!
  env.SCP_DIR = "\0"
  expect(up()).toEqual([])
  env.SCP_DIR = state
  // Windows reports a path below a plain file as missing, not as a stat error.
  if (process.platform !== "win32") {
    put(state)
    expect(up()).toEqual([])
    rmSync(state)
  }
  mkdirSync(dirname(config), { recursive: true })
  symlinkSync(`${config}.missing`, config)
  expect(up()).toEqual([])
  expect(codeHandles(env)).toBe(false)
})

test("credentials and cloud alone allow a fresh setup, saved together with --join", () => {
  const { env, setup, up } = machine()
  for (const file of ["credentials.json", "cloud.json"]) put(join(configDir(env), file), "{}")
  expect(setup({ write: true, join: "manual" })).toContain("--handles folder --write")
  expect(codeHandles(env)).toBe(true)
  expect(joinMode(env)).toBe("manual")
  expect(up()).toEqual([])
  expect(setup()).not.toContain("--handles")
})

test("explicit handles respect dry runs, preserve other keys and validate like --join", () => {
  const { config, env, setup } = machine()
  expect(() => parseSetupArgs(["--handles", "random"])).toThrow("--handles takes code or folder")
  expect(() => setup({ handles: "code", undo: true })).toThrow("not with --undo")
  expect(() => relaySetup({ handles: "folder", cowork: true }, { env, cwd: env.HOME!, out: () => {} })).toThrow("--cowork takes only")
  expect(setup({ handles: "code" })).toContain("handles: code, saved with --write")
  expect(existsSync(config)).toBe(false)
  put(config, "{")
  expect(() => setup({ handles: "code", write: true })).toThrow("must contain a JSON object")
  expect(readFileSync(config, "utf8")).toBe("{")
  const extra = { relay: "https://relay.example.com", other: { keep: true } }
  put(config, JSON.stringify(extra))
  const options = parseSetupArgs(["--join", "manual", "--handles", "code", "--write"])
  if (options === "help") throw new Error("expected setup options")
  expect(setup(options)).toContain("handles: code")
  expect(JSON.parse(readFileSync(config, "utf8"))).toEqual({ ...extra, join: "manual", handles: "code" })
  if (process.platform !== "win32") expect(statSync(config).mode & 0o777).toBe(0o600)
  setup({ handles: "folder", write: true })
  expect(codeHandles(env)).toBe(false)
  expect(joinMode(env)).toBe("manual")
})

test("repeat up and setup never rewrite a config, even without a valid setting", () => {
  for (const { text } of fixture.config) {
    const { config, setup, up } = machine()
    put(config, text)
    const ino = statSync(config).ino
    for (let i = 0; i < 2; i++) {
      expect(up()).toEqual([])
      expect(setup()).not.toContain("--handles")
    }
    expect(statSync(config).ino).toBe(ino)
    expect(readFileSync(config, "utf8")).toBe(text)
  }
})
