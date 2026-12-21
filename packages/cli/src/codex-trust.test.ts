import { afterEach, expect, setDefaultTimeout, spyOn, test } from "bun:test"
import * as childProcess from "node:child_process"
import { spawnSync } from "node:child_process"
import { createHash } from "node:crypto"
import {
  appendFileSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  realpathSync,
  renameSync,
  rmSync,
  statSync,
  symlinkSync,
  utimesSync,
  writeFileSync,
} from "node:fs"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { parse } from "smol-toml"
import { CODEX_ACTION } from "./codex-hooks"
import { codexHookStatus, codexHookTrust, codexTrustKey, codexTrustLines, installedCodexTrust, setupWithTrust, stderrLine } from "./codex-trust"

const unchecked =
  "Codex hook trust not checked. `swarm hooks install --harness codex --scope user --write` installs or updates SCP's Codex hooks, then checks trust."
const absent = "SCP's Codex hooks are not installed."
const turnedOff = "Codex hooks are turned off in Codex's config (features.hooks = false), so SCP's hooks will not run."
const trusted = "Codex hook trust (cached less than a minute ago). All swarm hooks are trusted or managed."
const childTestTimeout = 30_000
const reportingAndCleanupMs = 5000
const roots: string[] = []

setDefaultTimeout(childTestTimeout)

afterEach(() => {
  for (const root of roots.splice(0)) rmSync(root, { recursive: true, force: true })
})

// Inside a TOML basic string, DEL must also be escaped.
const tomlPath = (path: string) => JSON.stringify(path).slice(1, -1).replaceAll("\x7f", "\\u007f")

function fixture(mode = "trusted", linked = false) {
  const deadline = performance.now() + childTestTimeout - reportingAndCleanupMs
  const root = realpathSync(mkdtempSync(join(tmpdir(), "scp-probe-")))
  roots.push(root)
  const home = join(root, linked ? ".codex" : "codex-home")
  const bin = join(root, "codex")
  const log = join(root, "calls")
  const file = join(home, "hooks.json")
  const config = join(home, "config.toml")
  const state = join(root, "state")
  const env = {
    PATH: root,
    HOME: root,
    XDG_STATE_HOME: state,
    ...(linked ? {} : { CODEX_HOME: home }),
    CODEX_THREAD_ID: "omitted",
    OPENAI_API_KEY: "omitted",
    SCP_NATIVE: "0",
  }
  if (linked) {
    const target = join(root, "dot/codex")
    mkdirSync(target, { recursive: true })
    symlinkSync(target, home)
  } else mkdirSync(home)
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
  const keyPath = tomlPath(file)
  writeFileSync(
    config,
    `model = "omitted"
[features]
hooks = true
[plugins.example]
enabled = true
[mcp_servers.example]
command = "omitted"
[hooks.state."  ${keyPath}:stop:1:1"]
enabled = true
[hooks.state."${keyPath}:stop:1:1 "]
trusted_hash = "saved"
trusted_content_hash = "omitted"
extra = "omitted"
[hooks.state."/other/hooks.json:stop:1:1"]
enabled = false
[hooks.state."${keyPath}:user_prompt_submit:0:0"]
trusted_hash = "prompt"
`,
  )
  writeFileSync(
    bin,
    `#!${process.execPath}
const fs = require("node:fs")
const {HOME, CODEX_HOME} = process.env
const home = CODEX_HOME || HOME + "/.codex"
const config = fs.readFileSync(home + "/config.toml","utf8")
const mode = ${JSON.stringify(mode)}
const file = (mode === "resolved" ? fs.realpathSync(home) : home) + "/hooks.json"
const cwd = process.cwd()
const log = (item) => fs.appendFileSync(${JSON.stringify(log)}, JSON.stringify(item) + "\\n")
log({pid:process.pid, env:process.env, cwd, files:fs.readdirSync(cwd), mode:fs.statSync(HOME).mode & 511,
  config, text:fs.readFileSync(file, "utf8"), args:process.argv.slice(2)})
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
    return send({id:1,result:mode === "versionless" ? {} : {userAgent:"swarm/0.177.1 (test)"}})
  }
  if (msg.id !== 2) return
  switch(mode){
    case "versionless": break
    case "timeout": return setInterval(()=>{},1000)
    case "stderr": {
      const child = require("node:child_process").spawn("/bin/sleep", ["30"], {stdio:["ignore","ignore","inherit"]})
      fs.writeFileSync(${JSON.stringify(join(root, "background"))}, String(child.pid))
      break
    }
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
    case "split":
      prompt.sourcePath = fs.realpathSync(file)
      prompt.key = prompt.sourcePath + ":user_prompt_submit:0:0"
      break
    case "state":
    case "resolved": {
      const state = Bun.TOML.parse(config).hooks?.state
      for (const item of entry.hooks) item.trustStatus = state?.[item.key]?.trusted_hash === item.currentHash ? "trusted" : "untrusted"
      break
    }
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
  const run = (argv: string[], cwd?: string) => {
    const start = performance.now()
    const timeout = Math.max(1, Math.floor(deadline - start))
    const { error, status, signal, stdout, stderr } = spawnSync(argv[0]!, argv.slice(1), {
      env,
      cwd,
      encoding: "utf8",
      stdio: ["ignore", "pipe", "pipe"],
      timeout,
      killSignal: "SIGKILL",
    })
    const elapsed = Math.round(performance.now() - start)
    const code = (error as NodeJS.ErrnoException | undefined)?.code ?? "none"
    expect(error ?? status, `${argv.join(" ")}\n${elapsed} ms, status=${status}, signal=${signal}, error=${code}, stderr=${stderr}`).toBe(0)
    return { code: status!, output: stdout + stderr, stdout, stderr }
  }
  return { root, home, file, bin, config, state, env, calls, starts, run, deadline, mode: "write" as const }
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
  writeFileSync(g.config, `[features]\nhooks = true\n[hooks.state."${tomlPath(g.file)}:user_prompt_submit:0:0"]\nenabled = false\n`)
  expect(await codexHookTrust(g)).toMatchObject({ disabled: false, hooks: [{ status: "managed" }, { status: "disabled" }] })
  expect(await codexTrustLines(g)).toEqual([`! Codex has disabled the swarm hooks for UserPromptSubmit in ${g.file}.`])
  expect(g.starts()[0].config).toContain("enabled = false")
  expect(g.starts()[0].config).not.toContain("features")
})

test("trusted and managed hooks show only the cached plan summary", async () => {
  const f = fixture()
  expect(await codexTrustLines(f)).toEqual([])
  const cache = join(f.state, "scp", "codex-trust.json")
  const saved = JSON.parse(readFileSync(cache, "utf8"))
  for (const status of ["trusted", "managed"]) {
    for (const hook of saved.hooks) hook.status = status
    writeFileSync(cache, JSON.stringify(saved))
    expect(await codexTrustLines({ ...f, mode: "warning" })).toEqual([])
    expect(await codexTrustLines({ ...f, mode: "plan" })).toEqual([trusted])
  }
  expect(f.starts()).toHaveLength(1)
})

test("turning off hooks in Codex skips the trust probe", async () => {
  const f = fixture("mixed")
  writeFileSync(f.config, "[features]\nhooks = false\n")
  expect(await codexTrustLines(f)).toEqual([turnedOff])
  expect(await codexTrustLines({ ...f, mode: "warning" })).toEqual([])
  expect(await codexTrustLines({ ...f, mode: "plan" })).toEqual([])
  expect(f.calls()).toEqual([])
})

test("turning off hooks in Codex leaves a plan quiet without a cache", async () => {
  const f = fixture()
  writeFileSync(f.config, "features.hooks = false\n")
  expect(await codexTrustLines({ ...f, mode: "plan" })).toEqual([])
  expect(f.calls()).toEqual([])
})

test("turning off hooks in Codex is reported on write even without Codex on PATH", async () => {
  const f = fixture()
  writeFileSync(f.config, "[features]\nhooks = false\n")
  expect(await installedCodexTrust({ ...f.env, PATH: "" }, f.root, "write")).toEqual([turnedOff])
})

test("turning off hooks in Codex skips a symlinked hooks.json", async () => {
  const f = fixture()
  writeFileSync(f.config, "[features]\nhooks = false\n")
  const target = join(f.root, "elsewhere.json")
  renameSync(f.file, target)
  symlinkSync(target, f.file)
  expect(await codexTrustLines(f)).toEqual([turnedOff])
  expect(f.calls()).toEqual([])
})

test("a symlinked hooks.json uses the plain home and the original hook keys", async () => {
  const f = fixture("state")
  const target = join(f.root, "elsewhere.json")
  renameSync(f.file, target)
  symlinkSync(target, f.file)
  expect(await codexTrustLines(f)).toEqual([])
  const [start] = f.starts()
  expect(start.env.CODEX_HOME).toBe(join(dirname(start.cwd), ".codex"))
  expect(await codexTrustLines({ ...f, mode: "plan" })).toEqual([trusted])
})

const skipped = (file: string) => [`! Codex is skipping the swarm hooks for Stop, UserPromptSubmit in ${file}: they are not trusted.`, CODEX_ACTION]

test("a linked default home reports untrusted hooks at the original path", async () => {
  const f = fixture("state", true)
  rmSync(f.config)
  expect(await installedCodexTrust(f.env, f.root, "write")).toEqual(skipped(f.file))
  const [start] = f.starts()
  expect(start.env.CODEX_HOME).toBeUndefined()
  expect(start.env.HOME).toBe(join(dirname(start.cwd), "link"))
})

function assertScratchState(f: ReturnType<typeof fixture>, subdir: "link" | "home") {
  const [start] = f.starts()
  const file = join(dirname(start.cwd), subdir, ".codex/hooks.json")
  expect(parse(start.config)).toEqual({
    hooks: {
      state: {
        [`${file}:stop:1:1`]: { enabled: true, trusted_hash: "saved" },
        [`${file}:user_prompt_submit:0:0`]: { trusted_hash: "prompt" },
      },
    },
  })
  expect(existsSync(dirname(start.cwd))).toBe(false)
}

test("a linked default home copies trusted state to the scratch link", async () => {
  const f = fixture("state", true)
  expect(await codexTrustLines(f)).toEqual([])
  assertScratchState(f, "link")
})

test("trust saved only for the resolved home does not trust the link", async () => {
  const f = fixture("state", true)
  const resolved = tomlPath(realpathSync(f.file))
  writeFileSync(
    f.config,
    readFileSync(f.config, "utf8").replaceAll(tomlPath(f.file), () => resolved),
  )
  expect(await codexTrustLines(f)).toEqual(skipped(f.file))
  assertScratchState(f, "home")
})

test("changing the linked home target invalidates cached trust even with identical files", async () => {
  const f = fixture("state", true)
  const plan = () => installedCodexTrust(f.env, f.root, "plan")
  expect(await codexTrustLines(f)).toEqual([])
  expect(await plan()).toEqual([trusted])
  const next = join(f.root, "next")
  mkdirSync(next)
  copyFileSync(f.file, join(next, "hooks.json"))
  copyFileSync(f.config, join(next, "config.toml"))
  rmSync(f.home)
  symlinkSync(next, f.home)
  expect(await plan()).toEqual([unchecked])
  expect(await codexTrustLines(f)).toEqual([])
  expect(await plan()).toEqual([trusted])
  expect(f.starts()).toHaveLength(2)
})

test("setting CODEX_HOME to the same link changes the scratch environment and cache key", async () => {
  const f = fixture("state", true)
  const plan = () => installedCodexTrust(f.env, f.root, "plan")
  expect(await codexTrustLines(f)).toEqual([])
  f.env.CODEX_HOME = ""
  expect(await plan()).toEqual([trusted])
  f.env.CODEX_HOME = f.home
  expect(await plan()).toEqual([unchecked])
  expect(await installedCodexTrust(f.env, f.root, "write")).toEqual([])
  const start = f.starts()[1]
  expect(start.env.HOME).toBe(join(dirname(start.cwd), "link"))
  expect(start.env.CODEX_HOME).toBe(join(start.env.HOME, ".codex"))
  expect(await plan()).toEqual([trusted])
})

test("Codex can use the resolved state independently of the link state", async () => {
  const f = fixture("resolved", true)
  f.env.CODEX_HOME = f.home
  writeFileSync(
    f.config,
    `[hooks.state."${tomlPath(realpathSync(f.file))}:stop:1:1"]
trusted_hash = "saved"
[hooks.state."${tomlPath(f.file)}:stop:1:1"]
trusted_hash = "old"
[hooks.state."${tomlPath(f.file)}:user_prompt_submit:0:0"]
trusted_hash = "prompt"
`,
  )
  const warning = `! Codex is skipping the swarm hooks for UserPromptSubmit in ${f.file}: they are not trusted.`
  expect(await codexTrustLines(f)).toEqual([warning, CODEX_ACTION])
  expect((await codexHookStatus(f.env, f.root)).warnings).toEqual([warning])
})

test("a linked home rejects an inventory split across both paths", async () => {
  const f = fixture("split", true)
  expect(await codexHookTrust(f)).toMatchObject({ reason: "hooks/list did not match hooks.json" })
})

test("no binary, invalid config, ambiguous paths and absent hooks never start a server", async () => {
  const f = fixture()
  expect(await codexHookTrust({ ...f, bin: join(f.root, "missing") })).toMatchObject({ reason: "codex not found" })
  writeFileSync(f.config, "[")
  expect(await codexTrustLines(f)).toEqual(["Cannot tell whether Codex trusts the swarm hooks (could not parse config.toml)."])
  expect(await codexTrustLines({ ...f, mode: "plan" })).toEqual([unchecked])
  for (const bad of ['enabled = "true"', "trusted_hash = false", 'trusted_hash = "saved"\ntrusted_content_hash = 42']) {
    writeFileSync(f.config, `[hooks.state."${tomlPath(f.file)}:stop:1:1"]\n${bad}\n`)
    expect(await codexHookTrust(f)).toMatchObject({ reason: "invalid hooks.state in config.toml" })
  }
  writeFileSync(f.config, `[hooks.state."${tomlPath(f.home)}/./hooks.json:stop:1:1"]\nenabled = false`)
  expect(await codexHookTrust(f)).toMatchObject({ reason: "ambiguous hooks.json path" })
  symlinkSync(f.home, join(f.root, "alias"))
  expect(await codexHookTrust({ ...f, file: join(f.root, "alias", "hooks.json") })).toMatchObject({ reason: "ambiguous hooks.json path" })
  writeFileSync(f.file, '{"hooks":{"Stop":[{"hooks":[{"command":"echo swarm hook codex"}]}]}}')
  expect(await codexTrustLines(f)).toEqual([])
  rmSync(f.file)
  expect(await codexTrustLines(f)).toEqual([])
  expect(f.calls()).toEqual([])
})

test("live checks resolve Codex before config in plain and linked homes", async () => {
  const f = fixture()
  symlinkSync(f.home, join(f.root, "alias"))
  rmSync(f.bin)
  writeFileSync(f.config, "[")
  expect(await codexHookTrust(f)).toMatchObject({ reason: "codex not found" })
  expect(await codexHookTrust({ ...f, file: join(f.root, "alias/hooks.json") })).toMatchObject({ reason: "codex not found" })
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

test("only successful probes cache results, outside CODEX_HOME", async () => {
  const f = fixture("unsupported")
  expect(await codexTrustLines(f)).toEqual(["Cannot tell whether Codex trusts the swarm hooks (hooks/list failed or is unsupported)."])
  expect(await codexTrustLines({ ...f, mode: "plan" })).toEqual([unchecked])
  expect(f.starts()).toHaveLength(1)
  expect(existsSync(join(f.state, "scp", "codex-trust.json"))).toBe(false)
  const unknown = fixture("versionless")
  expect(await codexTrustLines(unknown)).toEqual([])
  expect(await codexTrustLines({ ...unknown, mode: "plan" })).toEqual([unchecked])
  expect(existsSync(join(unknown.state, "scp", "codex-trust.json"))).toBe(false)
  const g = fixture()
  const before = snapshot(g.home)
  const opts = { ...g, env: { ...g.env, SCP_DIR: g.home } }
  expect(await codexTrustLines(opts)).toEqual([])
  expect(await codexTrustLines({ ...opts, mode: "plan" })).toEqual([unchecked])
  expect(snapshot(g.home)).toEqual(before)
})

test("a symlink into CODEX_HOME above SCP_DIR prevents both cache writes and reads", async () => {
  for (const linked of [false, true]) {
    const f = fixture("trusted", linked)
    const alias = join(f.root, "alias")
    symlinkSync(f.home, alias)
    const opts = { ...f, env: { ...f.env, SCP_DIR: join(alias, "scp") } }
    expect(await codexTrustLines(opts)).toEqual([])
    expect(existsSync(join(f.home, "scp"))).toBe(false)
    expect(await codexTrustLines(f)).toEqual([])
    renameSync(join(f.state, "scp"), join(f.home, "scp"))
    expect(await codexTrustLines({ ...opts, mode: "plan" })).toEqual([unchecked])
    expect(f.starts()).toHaveLength(2)
  }
})

test("the setup plan distinguishes absent, unrelated and installed user hooks and requires Codex on PATH", async () => {
  const f = fixture()
  const plan = () => installedCodexTrust(f.env, f.root, "plan")
  expect(await plan()).toEqual([unchecked])
  writeFileSync(f.file, '{"hooks":{"Stop":[{"hooks":[{"command":"echo swarm hook codex"}]}]}}')
  expect(await plan()).toEqual([absent])
  rmSync(f.file)
  expect(await plan()).toEqual([absent])
  mkdirSync(join(f.root, ".local/bin"), { recursive: true })
  symlinkSync(f.bin, join(f.root, ".local/bin/codex"))
  expect(await installedCodexTrust({ ...f.env, PATH: "" }, f.root, "plan")).toEqual([])
  expect(f.starts()).toHaveLength(0)
})

test("the deadline reports the pending request or the server exit, even with inherited pipes", async () => {
  const pending = "started but did not answer initialize"
  const cases = [
    ["exec /bin/sleep 30", pending],
    [`/bin/sleep 5.05; echo '{"id":1,"result":{}}'; exec /bin/sleep 30`, pending],
    ["printf 'first\\nboom: bad thing\\n' >&2; /bin/sleep 30 & exit 3", "exited with code 3: boom: bad thing"],
    [`echo '{"id":1,"result":{}}'; read -r msg; read -r msg; printf 'discard\\n%4096s' '' >&2; /bin/sleep 30 & kill -TERM $$`, "exited on signal SIGTERM"],
    [
      `printf '%262144s\\n\\033[31m \\t\\377\\177\\302\\201${"🙂".repeat(201)}\\033[0m\\n \\n' x >&2; /bin/sleep 30 & exit 3`,
      `exited with code 3: �${"🙂".repeat(199)}...`,
    ],
  ] as const
  await Promise.all(
    cases.map(async ([script, phase]) => {
      const f = fixture()
      writeFileSync(f.bin, `#!/bin/sh\nread -r request\n${script}\n`)
      expect(await codexTrustLines(f)).toEqual([`Cannot tell whether Codex trusts the swarm hooks (timed out after 5 s; codex app-server ${phase}).`])
    }),
  )
})

test("the deadline reads buffered stderr exactly once before its readable event", async () => {
  const f = fixture()
  writeFileSync(f.bin, "#!/bin/sh\nread -r request\nprintf last >&2; /bin/sleep 30 & exit 3\n")
  const spawn = spyOn(childProcess, "spawn")
  try {
    const result = codexHookTrust(f)
    const child = spawn.mock.results[0]!.value as childProcess.ChildProcessWithoutNullStreams
    child.stderr.removeAllListeners("readable").on("readable", () => {})
    expect(await result).toMatchObject({ reason: "timed out after 5 s; codex app-server exited with code 3: last" })
  } finally {
    spawn.mockRestore()
  }
})

test("inherited stderr alone does not delay a server exit", async () => {
  const f = fixture()
  writeFileSync(f.bin, "#!/bin/sh\nread -r request\n/bin/sleep 30 >/dev/null & exit 3\n")
  expect(await codexHookTrust(f)).toMatchObject({ reason: "Codex exited before replying" })
})

test("a successful probe kills a descendant holding only stderr", async () => {
  const f = fixture("stderr")
  expect(await codexHookTrust(f)).toMatchObject({ disabled: false, hooks: [{ status: "trusted" }, { status: "trusted" }] })
  const pid = Number(readFileSync(join(f.root, "background"), "utf8"))
  const until = Math.min(f.deadline, performance.now() + 5000)
  for (;;) {
    try {
      process.kill(pid, 0)
    } catch (error) {
      expect(error).toMatchObject({ code: "ESRCH" })
      return
    }
    expect(performance.now(), `background process ${pid} survived`).toBeLessThan(until)
    await Bun.sleep(10)
  }
})

test("deadline kills and reaps a stuck server and removes scratch", async () => {
  const f = fixture("timeout")
  const before = snapshot(f.home)
  const time = Date.now()
  expect(await codexHookTrust(f)).toMatchObject({ reason: "timed out after 5 s; codex app-server answered initialize but not hooks/list" })
  expect(Date.now() - time).toBeLessThan(7000)
  const [start] = f.starts()
  expect(() => process.kill(start.pid, 0)).toThrow()
  expect(existsSync(start.env.HOME)).toBe(false)
  expect(snapshot(f.home)).toEqual(before)
})

test("the stderr excerpt removes format characters and line separators but keeps non-ASCII letters", () => {
  expect(stderrLine(Buffer.from("ab\u202Ecd"))).toBe("abcd")
  expect(stderrLine(Buffer.from("ab\u200Dcd"))).toBe("abcd")
  expect(stderrLine(Buffer.from("ab\u2028cd"))).toBe("abcd")
  expect(stderrLine(Buffer.from("ab\u2029cd"))).toBe("abcd")
  expect(stderrLine(Buffer.from("Größe naïve 日本"))).toBe("Größe naïve 日本")
})

test("the Codex trust key matches Rust", () => {
  const stamp = {
    size: 1234n,
    mtimeNs: 1700000000123456789n,
    ino: 98765n,
    ctimeNs: 1700000000987654321n,
    packageHash: createHash("sha256").update('{"version":"0.177.1"}').digest("hex"),
  }
  const key = codexTrustKey("/home/test/.codex/hooks.json", Buffer.from("{}"), Buffer.from('model = "test"\n'), "/pkg/bin/codex.js", stamp, "0.177.1")
  expect(key).toBe("1e671b0381a660d8b25f2f92a980bc55a2a9e7e9cb63beb824fc84d386e874e1")
})

test("the linked Codex trust key matches Rust", () => {
  const stamp = {
    size: 1234n,
    mtimeNs: 1700000000123456789n,
    ino: 98765n,
    ctimeNs: 1700000000987654321n,
    packageHash: createHash("sha256").update('{"version":"0.177.1"}').digest("hex"),
  }
  const linked = { real: "/home/test/dot/codex", explicit: false }
  const key = codexTrustKey("/home/test/.codex/hooks.json", Buffer.from("{}"), Buffer.from('model = "test"\n'), "/pkg/bin/codex.js", stamp, "0.177.1", linked)
  expect(key).toBe("f871ea1183d3b90b2b02432d5f040b224d987aacc48fd8e837a4ab3adf0ef2a3")
})

function fixtureKey(f: ReturnType<typeof fixture>, binary: string) {
  const { size, mtimeNs, ino, ctimeNs } = statSync(binary, { bigint: true })
  const stamp = { size, mtimeNs, ino, ctimeNs, packageHash: null }
  return codexTrustKey(f.file, readFileSync(f.file), readFileSync(f.config), binary, stamp, "0.177.1")
}

test("the saved key uses the full nanosecond timestamps from stat", async () => {
  const f = fixture()
  expect(await codexTrustLines(f)).toEqual([])
  const saved = JSON.parse(readFileSync(join(f.state, "scp", "codex-trust.json"), "utf8"))
  expect(saved.key).toBe(fixtureKey(f, f.bin))
  expect(await installedCodexTrust(f.env, f.root, "plan")).toEqual([trusted])
  expect(f.starts()).toHaveLength(1)
})

for (const [entry, target] of [
  ["bin", "bin/volta-shim"],
  ["bin", "bin/mise"],
  ["shims", "shims/codex"],
  ["shims", "bin/codex"],
  ["bin", "shims/bin/codex"],
] as const) {
  test(`Codex at ${entry}/codex resolving to ${target} ignores matching cache entries and never saves`, async () => {
    const f = fixture()
    const cache = join(f.state, "scp", "codex-trust.json")
    expect(await codexTrustLines(f)).toEqual([])
    const saved = JSON.parse(readFileSync(cache, "utf8"))
    const binary = join(f.root, target)
    f.env.PATH = join(f.root, entry)
    const bin = join(f.env.PATH, "codex")
    mkdirSync(dirname(binary), { recursive: true })
    mkdirSync(f.env.PATH, { recursive: true })
    renameSync(f.bin, binary)
    if (bin !== binary) symlinkSync(binary, bin)
    writeFileSync(cache, JSON.stringify({ ...saved, key: fixtureKey(f, binary) }))
    const printed = await installedCodexTrust(f.env, f.root, "plan")
    expect(await codexHookStatus(f.env, f.root)).toEqual({ warnings: [], advice: CODEX_ACTION })
    rmSync(cache)
    const live = await installedCodexTrust(f.env, f.root, "write")
    expect({ printed, live, saved: existsSync(cache) }).toEqual({ printed: [unchecked], live: [], saved: false })
    expect(f.starts()).toHaveLength(2)
  })
}

test.skipIf(process.getuid?.() === 0)("an unreadable package.json prevents caching but allows the live check", async () => {
  const f = fixture()
  f.env.PATH = join(f.root, "bin")
  mkdirSync(f.env.PATH)
  renameSync(f.bin, join(f.env.PATH, "codex"))
  const cache = join(f.state, "scp", "codex-trust.json")
  expect(await installedCodexTrust(f.env, f.root, "write")).toEqual([])
  expect(await installedCodexTrust(f.env, f.root, "plan")).toEqual([trusted])
  writeFileSync(join(f.root, "package.json"), "{}", { mode: 0o000 })
  expect(await installedCodexTrust(f.env, f.root, "plan")).toEqual([unchecked])
  rmSync(cache)
  expect(await installedCodexTrust(f.env, f.root, "write")).toEqual([])
  expect(existsSync(cache)).toBe(false)
  expect(f.starts()).toHaveLength(2)
})

function statusOutput(f: ReturnType<typeof fixture>, advice: string, warning = "") {
  const script = `
    import { runVerb } from ${JSON.stringify(join(import.meta.dir, "main.ts"))}
    const endpoints = ["local/z", "local/a"].map(address => ({
      address, kind: "agent", harness: "codex", presence: "online", hook_note: "no_hook_reported"
    }))
    const client = { request: async () => ({ endpoints, activity: [] }) }
    await runVerb({ client, me: null, where: "local" }, "status", {}, [], process.cwd())
  `
  const { stdout, stderr } = f.run([process.execPath, "--no-env-file", "-e", script], f.root)
  expect(stderr).toBe(warning)
  expect(stdout).toBe(`local

agents: 2 online, 0 idle, 0 offline
  codex: 2 no status

no swarm hook reported:
  local/a
  local/z
${advice}
`)
}

test("status explains when Codex hooks are off even without Codex on PATH", () => {
  const f = fixture()
  writeFileSync(f.config, "features.hooks = false\n")
  statusOutput(f, turnedOff)
  rmSync(f.bin)
  statusOutput(f, turnedOff)
  expect(f.calls()).toEqual([])
})

test("status suggests setup only for a current trusted or managed cache", async () => {
  const f = fixture("managed")
  await codexHookTrust(f)
  statusOutput(f, "Run `swarm setup` to check that swarm's hooks are installed for codex.")
  appendFileSync(f.config, "\n")
  statusOutput(f, CODEX_ACTION)
  writeFileSync(f.file, "{}")
  statusOutput(f, CODEX_ACTION)
  expect(f.starts()).toHaveLength(1)
})

test("status prints one review action with no cache or a cached warning", async () => {
  const f = fixture("mixed")
  statusOutput(f, CODEX_ACTION)
  await codexHookTrust(f)
  statusOutput(f, CODEX_ACTION, `! Codex is skipping the swarm hooks for Stop, UserPromptSubmit in ${f.file}: they are not trusted.\n`)
  expect(f.starts()).toHaveLength(1)
})

test("status matches the exact file bytes, binary path, size, mtime and version without starting Codex", async () => {
  const f = fixture("mixed")
  const time = new Date(1700000000000)
  for (const path of [f.file, f.config, f.bin]) utimesSync(path, time, time)
  await codexTrustLines(f)
  const status = async () => (await codexHookStatus(f.env, f.root)).warnings
  const hit = [`! Codex is skipping the swarm hooks for Stop, UserPromptSubmit in ${f.file}: they are not trusted.`]
  expect(await status()).toEqual(hit)
  const cache = join(f.state, "scp", "codex-trust.json")
  const text = readFileSync(cache, "utf8")
  expect(text).not.toMatch(/currentHash|saved|swarm hook codex/)
  const saved = JSON.parse(text)
  expect(saved.version).toBe("0.177.1")
  for (const path of [f.file, f.config]) {
    const original = readFileSync(path, "utf8")
    const changed = original.replace(path === f.file ? "echo" : "model", path === f.file ? "Echo" : "Model")
    expect(changed).not.toBe(original)
    writeFileSync(path, changed)
    utimesSync(path, time, time)
    expect(await status()).toEqual([])
    writeFileSync(path, original)
    expect(await status()).toEqual(hit)
  }
  rmSync(f.config)
  expect(await status()).toEqual([])
  await codexHookTrust(f)
  expect(await status()).toEqual(hit)
  writeFileSync(f.config, "")
  expect(await status()).toEqual([])
  rmSync(f.config)
  const next = join(f.root, "codex.js")
  copyFileSync(f.bin, next)
  utimesSync(next, time, time)
  expect(await codexTrustLines({ ...f, bin: next, mode: "plan" })).toEqual([unchecked])
  utimesSync(f.bin, time, new Date(time.getTime() + 1000))
  expect(await status()).toEqual([])
  appendFileSync(f.bin, "\n")
  utimesSync(f.bin, time, time)
  expect(await status()).toEqual([])
  expect(f.starts()).toHaveLength(2)
})

test("replacing Codex with identical bytes and mtime invalidates cached trust", async () => {
  const f = fixture()
  const time = new Date(1700000000000)
  utimesSync(f.bin, time, time)
  const plan = () => installedCodexTrust(f.env, f.root, "plan")
  expect(await codexTrustLines(f)).toEqual([])
  expect(await plan()).toEqual([trusted])
  const next = join(f.root, "next")
  copyFileSync(f.bin, next)
  utimesSync(next, time, time)
  expect(statSync(next).ino).not.toBe(statSync(f.bin).ino)
  renameSync(next, f.bin)
  expect(await plan()).toEqual([unchecked])
  expect(f.starts()).toHaveLength(1)
})

test("changing only package.json above the canonical bin directory invalidates cached trust", async () => {
  const f = fixture()
  const bin = join(f.root, "pkg/bin/codex.js")
  const manifest = join(f.root, "pkg/package.json")
  mkdirSync(join(f.root, "pkg/bin"), { recursive: true })
  renameSync(f.bin, bin)
  symlinkSync(bin, f.bin)
  writeFileSync(manifest, '{"version":"0.177.1"}')
  const plan = () => installedCodexTrust(f.env, f.root, "plan")
  expect(await codexTrustLines(f)).toEqual([])
  expect(await plan()).toEqual([trusted])
  writeFileSync(manifest, '{"version":"0.177.2"}')
  expect(await plan()).toEqual([unchecked])
  expect(f.starts()).toHaveLength(1)
})

test("corrupt and malformed cache entries are never used or repaired on a read", async () => {
  const f = fixture()
  await codexHookTrust(f)
  const cache = join(f.state, "scp", "codex-trust.json")
  const saved = JSON.parse(readFileSync(cache, "utf8"))
  for (const data of [
    "{",
    JSON.stringify(saved).replace(/"checkedAt":\d+/, '"checkedAt":1700000000.0'),
    ...[{ version: "0.177.2" }, { checkedAt: "today" }, { checkedAt: -1 }, { hooks: [] }, { hooks: [null, null] }].map((change) =>
      JSON.stringify({ ...saved, ...change }),
    ),
  ]) {
    writeFileSync(cache, data)
    expect(await installedCodexTrust(f.env, f.root, "plan")).toEqual([unchecked])
    expect(readFileSync(cache, "utf8")).toBe(data)
  }
  rmSync(cache)
  symlinkSync(f.config, cache)
  expect(await installedCodexTrust(f.env, f.root, "plan")).toEqual([unchecked])
  expect(f.starts()).toHaveLength(1)
})

test("setup plans never launch Codex, skipping undo, no-hooks and undetected Codex", async () => {
  const f = fixture("mixed")
  writeFileSync(join(f.root, "swarm"), "#!/bin/sh\n", { mode: 0o700 })
  const lines: string[] = []
  const deps = { env: f.env, cwd: f.root, out: (line: string) => lines.push(line), run: () => ({ code: 0, output: "swarm mcp swarm hook", timedOut: false }) }
  const options = { harness: "codex" }
  await setupWithTrust(options, deps)
  expect(f.starts()).toHaveLength(0)
  expect(lines).toContain(unchecked)
  expect(lines.join("\n")).toContain("Codex will skip new or changed swarm hooks")
  expect(lines.filter((line) => line.includes("Run `codex` interactively"))).toHaveLength(1)
  await setupWithTrust({ ...options, undo: true }, deps)
  await setupWithTrust({ ...options, hooks: false }, deps)
  await setupWithTrust(options, { ...deps, which: (name) => (name === "swarm" ? join(f.root, "swarm") : undefined) })
  expect(f.starts()).toHaveLength(0)
})

test("setup plans show cache age and up keeps the merge review but only warns on skipped hooks", async () => {
  const f = fixture()
  rmSync(f.file)
  writeFileSync(f.bin, readFileSync(join(import.meta.dir, "../../../crates/scp-cli/tests/fixtures/codex-trust.sh")))
  writeFileSync(join(f.root, "mode"), "trusted-setup\n")
  writeFileSync(join(f.root, "swarm"), "#!/bin/sh\necho 'swarm mcp swarm hook'\n", { mode: 0o700 })
  writeFileSync(f.config, `[mcp_servers.scp]\ncommand = "${tomlPath(f.root)}/swarm"\nargs = ["mcp", "--harness", "codex"]\n`)
  const run = async (now: Date, options = {}) => {
    const lines: string[] = []
    const code = await setupWithTrust({ harness: "codex", ...options }, { env: f.env, cwd: f.root, out: (line) => lines.push(line), now })
    expect(code, lines.join("\n")).toBe(0)
    return lines
  }
  const up = { write: true, fromUp: true }
  const first = await run(new Date(1700000000000), up)
  const review = "Codex will skip new or changed swarm hooks until reviewed."
  expect(first).toContain("  hooks: merge the swarm hooks into ~/codex-home/hooks.json")
  expect(first).toContain("      SessionStart: new -> 0:0")
  expect(first).toContain(`      ${review}`)
  expect(first.filter((line) => line.includes("Run `codex` interactively"))).toHaveLength(1)
  expect(first).toContain(review)
  expect(first.join("\n")).not.toMatch(/Codex hook trust|Codex is skipping/)
  expect(existsSync(join(f.root, "starts"))).toBe(false)
  await run(new Date(1700000000000), { write: true })
  const now = new Date(1700000120000)
  expect(await run(now)).toContain("Codex hook trust (cached 2 min ago). All swarm hooks are trusted or managed.")
  const quiet = await run(now, up)
  expect(quiet.join("\n")).not.toContain("Codex hook trust")
  writeFileSync(join(f.root, "mode"), "setup\n")
  await run(now, { write: true })
  const expected = [...quiet]
  const at = expected.findIndex((line) => line.includes("codex hooks: in place"))
  expect(at).toBeGreaterThan(-1)
  expected.splice(at + 1, 0, `! Codex is skipping the swarm hooks for SessionStart, UserPromptSubmit in ${f.file}: they are not trusted.`)
  expect(await run(now, up)).toEqual(expected)
  expect(readFileSync(join(f.root, "starts"), "utf8").trim().split("\n")).toHaveLength(2)
})

test("user hooks install keeps the merge preview and adds one cached warning", () => {
  const f = fixture()
  rmSync(f.file)
  writeFileSync(f.bin, readFileSync(join(import.meta.dir, "../../../crates/scp-cli/tests/fixtures/codex-trust.sh")))
  writeFileSync(join(f.root, "mode"), "install\n")
  const install = (...args: string[]) => {
    const argv = [process.execPath, "--no-env-file", join(import.meta.dir, "cli.ts"), "hooks", "install", "--harness", "codex", "--scope", "user", ...args]
    return f.run(argv, f.root).stdout
  }
  const written = install("--write")
  const warning = `! Codex is skipping the swarm hooks for SessionStart, UserPromptSubmit in ${f.file}: they are not trusted.`
  expect(written).toContain(`\n${warning}`)
  expect(written.match(/Run `codex` interactively/g)).toHaveLength(1)
  const printed = install("--print")
  expect(printed).not.toContain("Run `codex` interactively")
  const changed = install("--push-wait", "0")
  expect(changed).toContain("# --write: Codex will skip")
  expect(changed.match(/Run `codex` interactively/g)).toHaveLength(1)
  for (const preview of [printed, changed]) {
    expect(preview).not.toMatch(/Codex hook trust|! Codex has disabled/)
    expect(preview.split("\n").filter((line) => line.includes("Codex is skipping"))).toEqual([`# ${warning}`])
  }
  expect(readFileSync(join(f.root, "starts"), "utf8").trim().split("\n")).toHaveLength(1)
})
