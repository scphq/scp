import { afterEach, expect, test } from "bun:test"
import { spawnSync } from "node:child_process"
import {
  appendFileSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  rmSync,
  statSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { parse } from "smol-toml"
import { codexHookTrust, codexTrustLines, installedCodexTrust, setupWithTrust } from "./codex-trust"

const roots: string[] = []
afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true })
})

function fixture(mode = "trusted") {
  const root = realpathSync(mkdtempSync(join(tmpdir(), "scp-probe-")))
  roots.push(root)
  const home = join(root, "codex-home")
  const bin = join(root, "codex")
  const log = join(root, "calls")
  const file = join(home, "hooks.json")
  const config = join(home, "config.toml")
  const state = join(root, "state")
  const env = {
    PATH: root,
    HOME: root,
    XDG_STATE_HOME: state,
    CODEX_HOME: home,
    CODEX_THREAD_ID: "omitted",
    OPENAI_API_KEY: "omitted",
    SCP_NATIVE: "0",
  }
  mkdirSync(home)
  const ours = { type: "command", command: "swarm hook codex" }
  const other = { type: "command", command: "echo swarm hook codex" }
  writeFileSync(
    file,
    JSON.stringify(
      {
        hooks: {
          Stop: [{ hooks: [other] }, { hooks: [other, ours] }],
          UserPromptSubmit: [{ hooks: [ours] }],
        },
      },
      null,
      2,
    ),
  )
  writeFileSync(
    config,
    `model = "omitted"
[features]
hooks = true
[plugins.example]
enabled = true
[mcp_servers.example]
command = "omitted"
[hooks.state."  ${file}:stop:1:1"]
enabled = true
[hooks.state."${file}:stop:1:1 "]
trusted_hash = "saved"
trusted_content_hash = "omitted"
extra = "omitted"
[hooks.state."/other/hooks.json:stop:1:1"]
enabled = false
[hooks.state."${file}:user_prompt_submit:0:0"]
trusted_hash = "prompt"
`,
  )
  writeFileSync(
    bin,
    `#!${process.execPath}
const fs = require("node:fs")
const {HOME, CODEX_HOME} = process.env
const file = CODEX_HOME + "/hooks.json"
const cwd = process.cwd()
const mode = ${JSON.stringify(mode)}
const log = (item) => fs.appendFileSync(${JSON.stringify(log)}, JSON.stringify(item) + "\\n")
log({pid:process.pid, env:process.env, cwd, files:fs.readdirSync(cwd), mode:fs.statSync(HOME).mode & 511,
  config:fs.readFileSync(CODEX_HOME + "/config.toml","utf8"), text:fs.readFileSync(file, "utf8"), args:process.argv.slice(2)})
const send = item => console.log(JSON.stringify(item))
const hook = {key:file + ":stop:1:1",eventName:"stop",command:"swarm hook codex",enabled:true,trustStatus:"trusted",currentHash:"saved",source:"user",sourcePath:file}
const prompt = {...hook, key:file + ":user_prompt_submit:0:0",eventName:"userPromptSubmit",currentHash:"prompt"}
const entry = {cwd,hooks:[prompt,hook],warnings:[],errors:[]}
require("node:readline").createInterface({input:process.stdin}).on("line",line=>{
  const msg = JSON.parse(line)
  log(msg)
  if (msg.id === 1) {
    if (mode === "exit") process.exit(1)
    if (mode === "init") return send({id:1,error:{code:-1}})
    send({method:"notification"})
    return send({id:1,result:{}})
  }
  if (msg.id !== 2) return
  switch(mode){
    case "timeout": return setInterval(()=>{},1000)
    case "unsupported": return send({id:2,error:{code:-32601}})
    case "json": return console.log("{")
    case "oversize": return process.stdout.write("x".repeat(4194305))
    case "shape": return send({id:2,result:{}})
    case "id": return send({id:3,result:{}})
    case "missing": entry.hooks.pop(); break
    case "duplicate": entry.hooks.push(hook); break
    case "event": hook.eventName = "sessionEnd"; break
    case "command": hook.command = "echo swarm hook codex"; break
    case "source": hook.sourcePath = "/other/hooks.json"; break
    case "warnings": entry.warnings.push("bad hook"); break
    case "errors": entry.errors.push("bad config"); break
    case "mixed": hook.trustStatus="modified"; prompt.trustStatus="untrusted"; break
    case "disabled": prompt.enabled=false; prompt.trustStatus="untrusted"; hook.trustStatus="managed"; break
    default: hook.trustStatus=mode
  }
  send({id:2,result:{data:[entry]}})
})
`,
    { mode: 0o700 },
  )
  const calls = () =>
    existsSync(log)
      ? readFileSync(log, "utf8")
          .trim()
          .split("\n")
          .map((line) => JSON.parse(line))
      : []
  const starts = () => calls().filter((item) => item.pid)
  return { root, home, file, bin, config, state, env, calls, starts }
}

function snapshot(dir: string) {
  return readdirSync(dir)
    .sort()
    .map((name) => {
      const path = join(dir, name)
      return [name, statSync(path).mtimeMs, readFileSync(path, "utf8")]
    })
}

test("copies only user state into an isolated home, preserving groups and handler slots", async () => {
  const f = fixture()
  const before = snapshot(f.home)
  expect(await codexHookTrust(f)).toEqual({
    disabled: false,
    hooks: [
      { event: "Stop", key: `${f.file}:stop:1:1`, status: "trusted", currentHash: "saved" },
      { event: "UserPromptSubmit", key: `${f.file}:user_prompt_submit:0:0`, status: "trusted", currentHash: "prompt" },
    ],
  })
  const [start, init, initialized, list] = f.calls()
  expect(start.args).toEqual(["app-server"])
  expect(init).toMatchObject({ id: 1, method: "initialize", params: { clientInfo: { name: "swarm" } } })
  expect(initialized).toEqual({ method: "initialized" })
  expect(list).toEqual({ id: 2, method: "hooks/list", params: { cwds: [start.cwd] } })
  expect(f.calls()).toHaveLength(4)
  expect(start.mode).toBe(0o700)
  expect(start.files).toEqual([])
  expect(start.text).toBe(readFileSync(f.file, "utf8"))
  expect(start.env.PATH).toBe(f.env.PATH)
  for (const key of ["CODEX_HOME", "XDG_CONFIG_HOME", "XDG_STATE_HOME", "XDG_DATA_HOME", "XDG_CACHE_HOME"])
    expect(start.env[key]).toStartWith(`${start.env.HOME}/`)
  expect(JSON.stringify(start.env)).not.toContain("omitted")
  expect(start.cwd).toStartWith(`${start.env.HOME}/`)
  expect(parse(start.config)).toEqual({
    hooks: {
      state: {
        [`${start.env.CODEX_HOME}/hooks.json:stop:1:1`]: { enabled: true, trusted_hash: "saved" },
        [`${start.env.CODEX_HOME}/hooks.json:user_prompt_submit:0:0`]: { trusted_hash: "prompt" },
      },
    },
  })
  expect(existsSync(start.env.HOME)).toBe(false)
  expect(snapshot(f.home)).toEqual(before)
  expect(await codexTrustLines(f)).toEqual([])
})

test("reports only skipped events once and separates disabled hooks from managed hooks", async () => {
  const f = fixture("mixed")
  expect(await codexTrustLines(f)).toEqual([
    `! Codex is skipping the swarm hooks for Stop, UserPromptSubmit in ${f.file}: they are not trusted.`,
    'Run `codex` interactively once and choose "Trust all and continue" at "Hooks need review" (or approve the swarm hooks in /hooks).',
  ])
  const g = fixture("disabled")
  writeFileSync(g.config, `[features]\nhooks = false\n[hooks.state."${g.file}:user_prompt_submit:0:0"]\nenabled = false\n`)
  expect(await codexHookTrust(g)).toMatchObject({ disabled: true, hooks: [{ status: "managed" }, { status: "disabled" }] })
  expect(await codexTrustLines(g)).toEqual([
    "! Codex hooks are disabled by features.hooks = false in config.toml.",
    `! Codex has disabled the swarm hooks for UserPromptSubmit in ${g.file}.`,
  ])
  expect(g.starts()[0].config).toContain("enabled = false")
  expect(g.starts()[0].config).not.toContain("features")
})

test("no binary, invalid config, ambiguous paths and absent hooks never start a server", async () => {
  const f = fixture()
  expect(await codexHookTrust({ ...f, bin: join(f.root, "missing") })).toMatchObject({ reason: "codex not found" })
  writeFileSync(f.config, "[")
  expect(await codexTrustLines(f)).toEqual(["Cannot tell whether Codex trusts the swarm hooks (could not parse config.toml)."])
  expect(await codexTrustLines({ ...f, cached: true })).toEqual([])
  for (const bad of ['enabled = "true"', "trusted_hash = false", 'trusted_hash = "saved"\ntrusted_content_hash = 42']) {
    writeFileSync(f.config, `[hooks.state."${f.file}:stop:1:1"]\n${bad}\n`)
    expect(await codexHookTrust(f)).toMatchObject({ reason: "invalid hooks.state in config.toml" })
  }
  writeFileSync(f.config, `[hooks.state."${f.home}/./hooks.json:stop:1:1"]\nenabled = false`)
  expect(await codexHookTrust(f)).toMatchObject({ reason: "ambiguous hooks.json path" })
  symlinkSync(f.home, join(f.root, "alias"))
  expect(await codexHookTrust({ ...f, file: join(f.root, "alias", "hooks.json") })).toMatchObject({ reason: "ambiguous hooks.json path" })
  writeFileSync(f.file, '{"hooks":{"Stop":[{"hooks":[{"command":"echo swarm hook codex"}]}]}}')
  expect(await codexTrustLines(f)).toEqual([])
  rmSync(f.file)
  expect(await codexTrustLines(f)).toEqual([])
  expect(f.calls()).toEqual([])
})

for (const mode of [
  "unsupported",
  "init",
  "exit",
  "json",
  "shape",
  "oversize",
  "id",
  "missing",
  "duplicate",
  "event",
  "source",
  "command",
  "warnings",
  "errors",
  "unknown",
]) {
  test(`cannot tell after ${mode}, removes scratch and leaves the original alone`, async () => {
    const f = fixture(mode)
    const before = snapshot(f.home)
    const result = await codexHookTrust(f)
    expect(result).toHaveProperty("reason")
    if (mode === "unsupported") expect(result).toMatchObject({ reason: "hooks/list failed or is unsupported" })
    expect(existsSync(f.starts()[0].env.HOME)).toBe(false)
    expect(snapshot(f.home)).toEqual(before)
  })
}

test("status does not cache failed probes or write into CODEX_HOME", async () => {
  const f = fixture("unsupported")
  const opts = { ...f, cached: true }
  expect(await codexTrustLines(opts)).toEqual([])
  expect(await codexTrustLines(opts)).toEqual([])
  expect(f.starts()).toHaveLength(2)
  const g = fixture()
  const before = snapshot(g.home)
  expect(await codexTrustLines({ ...g, env: { ...g.env, SCP_DIR: g.home }, cached: true })).toEqual([])
  expect(snapshot(g.home)).toEqual(before)
})

test("deadline kills and reaps a stuck server and removes scratch", async () => {
  const f = fixture("timeout")
  const before = snapshot(f.home)
  const time = Date.now()
  expect(await codexHookTrust(f)).toMatchObject({ reason: "timed out after 5 s" })
  expect(Date.now() - time).toBeLessThan(7000)
  const [start] = f.starts()
  expect(() => process.kill(start.pid, 0)).toThrow()
  expect(existsSync(start.env.HOME)).toBe(false)
  expect(snapshot(f.home)).toEqual(before)
}, 9000)

test("status reuses the result without spawning and invalidates on each file and executable change", async () => {
  const f = fixture("mixed")
  const before = snapshot(f.home)
  const status = () => installedCodexTrust(f.env, f.root, true)
  const lines = await status()
  expect(lines).toHaveLength(2)
  expect(await status()).toEqual(lines)
  expect(f.starts()).toHaveLength(1)
  expect(snapshot(f.home)).toEqual(before)
  const cache = join(f.state, "scp", "codex-trust.json")
  expect(readFileSync(cache, "utf8")).not.toMatch(/currentHash|saved|swarm hook codex/)
  writeFileSync(cache, "{")
  expect(await status()).toEqual(lines)
  expect(f.starts()).toHaveLength(2)
  let calls = 2
  for (const path of [f.file, f.config, f.bin]) {
    const at = statSync(path).mtime
    utimesSync(path, at, new Date(at.getTime() - 10000))
    await status()
    expect(f.starts()).toHaveLength(++calls)
    const previous = statSync(path).mtime
    appendFileSync(path, "\n")
    utimesSync(path, previous, previous)
    await status()
    expect(f.starts()).toHaveLength(++calls)
  }
  rmSync(f.config)
  await status()
  expect(f.starts()).toHaveLength(++calls)
  await status()
  expect(f.starts()).toHaveLength(calls)
  const next = join(f.root, "next")
  copyFileSync(f.bin, next)
  const time = statSync(f.bin).mtime
  utimesSync(next, time, time)
  const opts = { ...f, bin: next, cached: true }
  await codexHookTrust(opts)
  expect(f.starts()).toHaveLength(++calls)
  await codexHookTrust(opts)
  expect(f.starts()).toHaveLength(calls)
  await codexHookTrust({ ...opts, cached: false })
  expect(f.starts()).toHaveLength(++calls)
  const env = { ...f.env, SCP_DIR: join(f.root, "broker") }
  await codexHookTrust({ ...opts, env })
  expect(existsSync(join(env.SCP_DIR, "codex-trust.json"))).toBe(true)
  expect(f.starts()).toHaveLength(++calls)
}, 15000)

test("setup checks current hooks on dry runs, skipping undo, no-hooks and undetected Codex", async () => {
  const f = fixture("mixed")
  writeFileSync(join(f.root, "swarm"), "#!/bin/sh\n", { mode: 0o700 })
  const lines: string[] = []
  const deps = { env: f.env, cwd: f.root, out: (line: string) => lines.push(line), run: () => ({ code: 0, output: "swarm mcp swarm hook" }) }
  const options = { harness: "codex" }
  await setupWithTrust(options, deps)
  expect(lines.join("\n")).toContain("! Codex is skipping the swarm hooks for Stop, UserPromptSubmit")
  expect(lines.join("\n")).toContain("Codex will skip new or changed swarm hooks")
  expect(lines.filter((line) => line.includes("Run `codex` interactively"))).toHaveLength(1)
  await setupWithTrust({ ...options, undo: true }, deps)
  await setupWithTrust({ ...options, hooks: false }, deps)
  await setupWithTrust(options, { ...deps, which: (name) => (name === "swarm" ? join(f.root, "swarm") : undefined) })
  expect(f.starts()).toHaveLength(1)
})

test("user hooks install comments print notes and shows the review action once", () => {
  const f = fixture()
  rmSync(f.file)
  writeFileSync(f.bin, readFileSync(join(import.meta.dir, "../../../crates/scp-cli/tests/fixtures/codex-trust.sh")))
  writeFileSync(join(f.root, "mode"), "install\n")
  const install = (...args: string[]) => {
    const argv = ["--no-env-file", join(import.meta.dir, "cli.ts"), "hooks", "install", "--harness", "codex", "--scope", "user", ...args]
    const { status, stdout, stderr } = spawnSync(process.execPath, argv, { env: f.env, cwd: f.root, encoding: "utf8", timeout: 5000 })
    expect(status, stderr).toBe(0)
    expect(stdout.match(/Run `codex` interactively/g)).toHaveLength(1)
    return stdout
  }
  const written = install("--write")
  expect(written).toContain("\n! Codex is skipping the swarm hooks for SessionStart, UserPromptSubmit")
  const printed = install("--print")
  expect(printed).toContain("\n# ! Codex has disabled")
  expect(printed).toContain("\n# ! Codex is skipping")
  expect(printed).toContain("\n# Run `codex` interactively")
  expect(install("--push-wait", "0")).toContain("# --write: Codex will skip")
}, 20000)
