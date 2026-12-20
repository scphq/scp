import { afterEach, describe, expect, setDefaultTimeout, test } from "bun:test"
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readdirSync, readFileSync, realpathSync, rmSync, statSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { startBroker } from "@scp-dev/broker"
import { codexTrustKey } from "./codex-trust"
import { harnessPath, swarmBinary } from "./test-setup"

setDefaultTimeout(60_000)

const entry = join(import.meta.dir, "cli.ts")
const MARKERS = /^(CLAUDECODE|CLAUDE_PID|CLAUDE_CODE_|OPENCODE|GROK_|MUSE_|KIMI_|CODEX_|SCP_)/
const roots: string[] = []
afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true })
})

function fixture() {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "install-")))
  roots.push(root)
  const bin = join(root, "bin")
  const ran = join(root, "ran")
  mkdirSync(bin)
  for (const name of ["claude", "codex", "grok", "opencode", "agy", "muse", "kimi"]) {
    writeFileSync(join(bin, name), `#!/bin/sh\necho ${name} "$@" >> ${JSON.stringify(ran)}\nif [ "$1" = app-server ]; then read -r line; fi\n`)
    chmodSync(join(bin, name), 0o755)
  }
  writeFileSync(join(bin, "swarm"), "#!/bin/sh\necho 'swarm mcp swarm hook'\n", { mode: 0o755 })
  const home = () => {
    const dir = mkdtempSync(join(root, "home-"))
    mkdirSync(join(dir, "proj", ".git"), { recursive: true })
    return dir
  }
  return { root, home, ran }
}

function environment(engine: "ts" | "native", dir: string, log?: string) {
  const env: Record<string, string> = {}
  for (const [key, value] of Object.entries(process.env)) if (value !== undefined && !MARKERS.test(key)) env[key] = value
  Object.assign(env, {
    HOME: dir,
    CLAUDE_CONFIG_DIR: join(dir, ".claude"),
    CODEX_HOME: join(dir, ".codex"),
    XDG_CONFIG_HOME: join(dir, ".config"),
    PATH: harnessPath(join(dir, "..", "bin")),
    XDG_STATE_HOME: join(dir, ".state"),
    SCP_DIR: join(dir, "..", "relay"),
    ...(engine === "native" ? { SCP_NATIVE: "1", SCP_SWARM_BIN: swarmBinary!, ...(log ? { SCP_ROUTE_LOG: log } : {}) } : { SCP_NATIVE: "0" }),
  })
  return env
}

function swarm(engine: "ts" | "native", dir: string, args: string[], log?: string) {
  const env = environment(engine, dir, log)
  const result = Bun.spawnSync([process.execPath, "--no-env-file", entry, ...args], { env, cwd: join(dir, "proj"), stdout: "pipe", stderr: "pipe" })
  const strip = (text: string) => text.replaceAll(dir, "<home>").replace(/\.bak-\d{14}/g, ".bak-<stamp>")
  return { code: result.exitCode, stdout: strip(result.stdout.toString()), stderr: strip(result.stderr.toString()) }
}

/** every file under `dir`, backups by their stamp-free name */
function files(dir: string): Record<string, string> {
  const found: Record<string, string> = {}
  const walk = (at: string, rel: string) => {
    for (const name of readdirSync(at, { withFileTypes: true })) {
      if (name.name === ".git" || (rel === "" && (name.name === "Library" || name.name === ".cache" || name.name === ".bun"))) continue
      const path = join(at, name.name)
      const key = `${rel}${name.name}`.replace(/\.bak-\d{14}/, ".bak-<stamp>")
      if (name.isDirectory()) walk(path, `${key}/`)
      else found[key] = readFileSync(path, "utf8")
    }
  }
  walk(dir, "")
  return found
}

const SETTINGS = '{\n    "model": "opus",\n    "n": 1e3,\n    "hooks": {"Notification": [{"hooks": [{"type": "command", "command": "notify"}]}]}\n}'

const INSTALLS: string[][] = [
  ["--harness", "claude", "--scope", "user"],
  ["--harness", "claude"],
  ["--harness", "codex", "--scope", "user", "--push-wait", "0"],
  ["--harness", "codex", "--block-stop-on-unread"],
  ["--harness", "opencode", "--scope", "user"],
  ["--harness", "agy", "--scope", "user", "--block-stop-on-unread"],
  ["--harness", "muse", "--push-wait", "45"],
]

const user = ["hooks", "install", "--harness", "codex", "--scope", "user"]

function owned() {
  const { root, home, ran } = fixture()
  const dir = home()
  const file = join(dir, ".codex", "hooks.json")
  mkdirSync(join(dir, ".codex"))
  writeFileSync(file, '{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"swarm hook codex"}]}]}}')
  return { root, dir, ran, file }
}

for (const engine of ["ts", "native"] as const) {
  describe.skipIf(engine === "native" && !swarmBinary)(`Codex user hooks (${engine})`, () => {
    test("install and setup plans with owned hooks start no harness", () => {
      const { dir, ran, file } = owned()
      const before = readFileSync(file, "utf8")
      for (const args of [user, [...user, "--print"], ["setup", "--harness", "codex"]]) {
        const result = swarm(engine, dir, args)
        expect(result.code, result.stderr).toBe(0)
        expect(existsSync(ran)).toBe(false)
        if (args[0] === "setup") {
          expect(result.stdout).toContain("Codex hook trust not checked")
          expect(result.stdout).toContain("swarm hooks install --harness codex --scope user --write")
          expect(result.stdout).toContain("installs or updates")
        } else expect(result.stdout).not.toContain("Codex hook trust")
        expect(readFileSync(file, "utf8")).toBe(before)
      }
      for (const args of [
        ["setup", "--undo"],
        ["setup", "--no-hooks"],
        ["setup", "--help"],
        ["hooks", "--help"],
        ["mcp", "install", "--harness", "codex"],
      ]) {
        const result = swarm(engine, dir, args)
        expect(result.code, result.stderr).toBe(0)
        expect(result.stdout).not.toContain("Codex hook trust")
        expect(existsSync(ran)).toBe(false)
      }
    })

    test("turning off hooks in Codex omits review and reports the setting only on a user write", () => {
      const { dir, ran } = owned()
      writeFileSync(join(dir, ".codex", "config.toml"), "[features]\nhooks = false\n")
      const turnedOff = "Codex hooks are turned off in Codex's config (features.hooks = false), so SCP's hooks will not run."
      for (const scope of ["project", "user"]) {
        for (const write of [false, true]) {
          const args = ["hooks", "install", "--harness", "codex", "--scope", scope]
          const result = swarm(engine, dir, write ? [...args, "--write"] : args)
          expect(result.code, result.stderr).toBe(0)
          expect(result.stdout).toContain("SessionStart: new -> 0:0")
          expect(result.stdout).not.toMatch(/Codex will skip|Run `codex` interactively|Cannot tell whether Codex/)
          expect(result.stdout.split(turnedOff)).toHaveLength(write && scope === "user" ? 2 : 1)
          expect(existsSync(ran)).toBe(false)
        }
      }
    })

    test("one app-server per write, including a no-op, and none on a subsequent print", () => {
      const { dir, ran } = owned()
      for (let count = 1; count <= 2; count++) {
        const result = swarm(engine, dir, [...user, "--write"])
        expect(result.code, result.stderr).toBe(0)
        expect(result.stdout).toContain("Cannot tell whether Codex trusts")
        expect(readFileSync(ran, "utf8")).toBe("codex app-server\n".repeat(count))
        expect(swarm(engine, dir, user).stdout).not.toContain("# Codex hook trust")
        expect(readFileSync(ran, "utf8")).toBe("codex app-server\n".repeat(count))
      }
    })

    test("a silent Codex times out without failing the write or hanging the next plan", () => {
      const { root, dir, ran } = owned()
      writeFileSync(join(root, "bin", "codex"), `#!/bin/sh\necho codex "$@" >> ${JSON.stringify(ran)}\nexec /bin/sleep 30\n`)
      const start = Date.now()
      const result = swarm(engine, dir, [...user, "--write"])
      expect(result.code, result.stderr).toBe(0)
      expect(result.stdout).toContain(
        "Cannot tell whether Codex trusts the swarm hooks (timed out after 5 s; codex app-server started but did not answer initialize).",
      )
      expect(Date.now() - start).toBeLessThan(8000)
      expect(swarm(engine, dir, user).stdout).not.toContain("# Codex hook trust")
      expect(readFileSync(ran, "utf8")).toBe("codex app-server\n")
      expect(existsSync(join(root, "relay", "codex-trust.json"))).toBe(false)
    })

    test("status and watch only warn about untrusted or modified hooks in a matching cache and start no harness", async () => {
      const { root, dir, ran, file } = owned()
      const env = environment(engine, dir)
      const broker = await startBroker({ dir: env.SCP_DIR!, idleMs: 0, policyPath: join(root, "policy.json") })
      const status = async (PATH = env.PATH!, ...args: string[]) => {
        const child = Bun.spawn([process.execPath, "--no-env-file", entry, "status", ...args], {
          env: { ...env, PATH },
          cwd: dir,
          stdout: "pipe",
          stderr: "pipe",
        })
        const [code, stdout, stderr] = await Promise.all([child.exited, child.stdout.text(), child.stderr.text()])
        expect(code, stderr).toBe(0)
        expect(existsSync(ran)).toBe(false)
        return { stdout, stderr }
      }
      const watch = async () => {
        const child = Bun.spawn([process.execPath, "--no-env-file", entry, "watch"], { env, cwd: dir, stdout: "ignore", stderr: "pipe" })
        const timer = setTimeout(() => child.kill(), 10000)
        let notes = ""
        try {
          for await (const chunk of child.stderr) {
            notes += new TextDecoder().decode(chunk)
            if (notes.includes("watching the fleet (Ctrl-C to stop)\n")) break
          }
        } finally {
          clearTimeout(timer)
          child.kill()
          await child.exited
        }
        expect(existsSync(ran)).toBe(false)
        return notes
      }
      const watching = "swarm: watching the fleet (Ctrl-C to stop)\n"
      try {
        const cache = join(env.SCP_DIR!, "codex-trust.json")
        const baseline = await status(harnessPath())
        expect(baseline.stderr).toBe("")
        expect(await status()).toEqual(baseline)
        expect(await watch()).toBe(watching)
        expect(existsSync(cache)).toBe(false)
        writeFileSync(cache, "{")
        const corrupt = await status(env.PATH, "--all", "--json")
        expect(JSON.parse(corrupt.stdout)).toHaveProperty("endpoints")
        expect(corrupt.stderr).toBe("")
        expect(readFileSync(cache, "utf8")).toBe("{")

        const bin = join(root, "bin", "codex")
        const { size, mtimeNs, ino, ctimeNs } = statSync(bin, { bigint: true })
        const version = "0.177.1"
        const key = codexTrustKey(file, readFileSync(file), undefined, bin, { size, mtimeNs, ino, ctimeNs, packageHash: null }, version)
        const warning = `! Codex is skipping the swarm hooks for Stop in ${file}: they are not trusted.\n`
        for (const state of ["trusted", "managed", "disabled", "untrusted", "modified"]) {
          const hooks = [{ event: "Stop", key: `${file}:stop:0:0`, status: state }]
          const saved = JSON.stringify({ key, version, checkedAt: 1, disabled: false, hooks })
          writeFileSync(cache, saved)
          const stderr = state === "modified" || state === "untrusted" ? warning : ""
          expect(await status()).toEqual({ stdout: baseline.stdout, stderr })
          expect(readFileSync(cache, "utf8")).toBe(saved)
        }
        const json = await status(env.PATH, "--json")
        expect(JSON.parse(json.stdout)).toHaveProperty("endpoints")
        expect(json.stderr).toBe(warning)
        expect(await watch()).toBe(warning + watching)
        writeFileSync(file, `${readFileSync(file, "utf8")}\n`)
        expect(await status()).toEqual(baseline)
        rmSync(file)
        expect(await status()).toEqual(baseline)
      } finally {
        await broker.stop()
      }
    })
  })
}

describe.skipIf(!swarmBinary)("hooks install and mcp install, TypeScript against native", () => {
  test("an install by either engine is up to date for the other, and both write the same files", () => {
    const { root, home } = fixture()
    const log = join(root, "route.log")
    const seeded = () => {
      const dir = home()
      mkdirSync(join(dir, ".claude"), { recursive: true })
      writeFileSync(join(dir, ".claude", "settings.json"), SETTINGS)
      mkdirSync(join(dir, "proj", ".agents"), { recursive: true })
      writeFileSync(join(dir, "proj", ".agents", "hooks.json"), '{"other": 1.50, "scp": {"old": true}}')
      return dir
    }
    for (const args of INSTALLS) {
      const written: Record<string, { stdout: string; files: Record<string, string> }> = {}
      for (const [first, second] of [
        ["ts", "native"],
        ["native", "ts"],
      ] as const) {
        const dir = seeded()
        const wrote = swarm(first, dir, ["hooks", "install", ...args, "--write"], log)
        expect(wrote.code).toBe(0)
        const after = files(dir)
        written[first] = { stdout: wrote.stdout, files: after }
        if (args[1] === "codex" && args.includes("user")) {
          const preview = swarm(second, dir, ["hooks", "install", ...args], log)
          expect(preview.stdout).not.toContain("# Codex hook trust")
        }
        const again = swarm(second, dir, ["hooks", "install", ...args, "--write"], log)
        expect({ args, second, code: again.code, stdout: again.stdout.split("\n")[0] }).toEqual({
          args,
          second,
          code: 0,
          stdout: expect.stringContaining("already has the swarm hooks"),
        })
        expect(files(dir)).toEqual(after)
      }
      expect({ args, ...written.native }).toEqual({ args, ...written.ts })
    }
    expect(readFileSync(log, "utf8")).toContain("hooks native run")
  })

  test("a settings file the native engine cannot keep is refused and left as it was, and an unreadable one is refused alike", () => {
    const { root, home, ran } = fixture()
    const log = join(root, "surrogate.log")
    for (const engine of ["ts", "native"] as const) {
      const dir = home()
      mkdirSync(join(dir, ".codex"))
      writeFileSync(join(dir, ".codex", "hooks.json"), "{")
      expect(swarm(engine, dir, [...user, "--write"], log).code).toBe(125)
      expect(swarm(engine, dir, user, log).stdout).not.toContain("# Codex hook trust")
      expect(existsSync(ran)).toBe(false)
    }
    const seeded = (text: string | Buffer) => {
      const dir = home()
      mkdirSync(join(dir, ".claude"), { recursive: true })
      writeFileSync(join(dir, ".claude", "settings.json"), text)
      return dir
    }
    const args = ["hooks", "install", "--harness", "claude", "--scope", "user", "--write"]
    for (const [text, reason] of [
      ['{"keep": "\\ud800", "\\ud800": 1, "\\ud801": 2}', "lone surrogate"],
      ['{"hooks": {"__proto__": [{"hooks": [{"command": "mine"}]}], "Stop": []}}', "__proto__ event"],
      [Buffer.from([0x7b, 0x22, 0x61, 0x22, 0x3a, 0x22, 0xff, 0x22, 0x7d]), "not valid UTF-8"],
    ] as const) {
      const dir = seeded(text)
      const before = files(dir)
      const refused = swarm("native", dir, args, log)
      expect(refused.code).toBe(125)
      expect(refused.stdout).toBe("")
      expect(refused.stderr).toContain(reason)
      expect(refused.stderr).toContain(".claude/settings.json")
      expect(files(dir)).toEqual(before)
    }
    expect(readFileSync(log, "utf8")).not.toContain("hooks ts")
    const detail = (text: string) => text.replace(/is not valid JSON \(.*\)/, "is not valid JSON (<parse error>)")
    for (const text of ["{x", "", "null", '{"hooks": []}', '{"hooks": {"Stop": [{"hooks": [{"command": {"toString": null}}]}]}}']) {
      const [a, b] = [seeded(text), seeded(text)]
      const [fromTs, fromNative] = [swarm("ts", a, args), swarm("native", b, args, log)]
      expect({
        text,
        code: fromNative.code,
        stdout: fromNative.stdout,
        stderr: detail(fromNative.stderr).replace("Cannot convert object to primitive value", "No default value"),
      }).toEqual({
        text,
        code: fromTs.code,
        stdout: fromTs.stdout,
        stderr: detail(fromTs.stderr),
      })
      expect(files(b)).toEqual(files(a))
    }
  })

  test("printed snippets, mcp install lines and refusals are the same", () => {
    const { root, home, ran } = fixture()
    const dir = home()
    const cases = [
      ...INSTALLS.map((args) => ["hooks", "install", ...args]),
      ["hooks", "install", "--harness", "grok"],
      ["hooks", "install", "--harness", "claude", "--push-wait", "later"],
      ["hooks", "install", "--harness", "claude", "--push-wait", "3601"],
      ["hooks", "install", "--harness", "claude", "--write", "--print"],
      ["hooks", "install", "--harness", "claude", "--as", "x"],
      ["hooks", "uninstall"],
      ["hooks"],
      ...["claude", "codex", "grok", "opencode", "agy", "muse", "vim"].flatMap((harness) => [
        ["mcp", "install", "--harness", harness],
        ["mcp", "install", "--harness", harness, "--as", "lane-impl"],
      ]),
      ["mcp", "install", "--harness", "claude", "--as", "me"],
      ["--as", "lane", "mcp", "install", "--harness", "codex"],
      ["mcp", "install", "--harness", "claude", "--channels"],
      ["mcp", "install", "extra", "--harness", "claude"],
    ]
    const log = join(root, "print.log")
    for (const engine of ["ts", "native"] as const) {
      const preview = swarm(engine, dir, user, log)
      expect(preview.stdout).not.toContain("# SCP's Codex hooks are not installed.")
      expect(preview.stdout).not.toContain("Codex hook trust not checked")
    }
    for (const args of cases) {
      const ts = swarm("ts", dir, args)
      const native = swarm("native", dir, args, log)
      expect({ args, ...native }).toEqual({ args, ...ts })
    }
    expect(existsSync(ran)).toBe(false)
    const routed = readFileSync(log, "utf8")
    expect(routed).toContain("hooks native run")
    expect(routed).toContain("mcp native run")
  })
})
