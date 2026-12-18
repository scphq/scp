import { describe, expect, test } from "bun:test"
import { existsSync, lstatSync, mkdirSync, mkdtempSync, readFileSync, readlinkSync, rmSync, statSync, symlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { bgMount, bgDir, CHANNEL_FLAGS, claudeArgv, claudeCommand, claudeLaunchArgs, mountHint, resumeTarget } from "./claude"
import { setJoinMode } from "./relay"
import { CHANNELS_ENV } from "./common"
import { launchedWithChannels } from "./mcp"
import { SELF } from "./term"
import { harnessPath } from "./test-setup"
import pkg from "../package.json" with { type: "json" }

function fixture(mount?: string[]) {
  const home = mkdtempSync(join(tmpdir(), "scp-claude-"))
  const bin = join(home, "bin")
  mkdirSync(bin)
  const record = join(home, "record")
  writeFileSync(
    join(bin, "claude"),
    [
      "#!/bin/sh",
      `if [ "$1" = agents ]; then env > "${record}.agents-env"; cat "${home}/agents.json" 2>/dev/null || echo '[]'; exit "$(cat "${home}/agents.status" 2>/dev/null || echo 0)"; fi`,
      `printf '%s\\n' "$@" > "${record}.args"`,
      `printf '%s\\n' "$SCP_NAME" "$${CHANNELS_ENV}" "$SCP_GRANT" > "${record}.env"`,
      `env > "${record}.all-env"`,
      `for a in "$@"; do [ "$a" = --bg ] && { echo 'backgrounded · 1a2b3c4d (idle)'; exit 0; }; done`,
      "exit 7",
      "",
    ].join("\n"),
    { mode: 0o755 },
  )
  if (mount) writeFileSync(join(home, ".claude.json"), JSON.stringify({ mcpServers: { scp: { type: "stdio", command: "swarm", args: mount } } }))
  const env = { HOME: home, PATH: harnessPath(bin) }
  return {
    home,
    env,
    args: () => readFileSync(`${record}.args`, "utf8"),
    allEnv: () => readFileSync(`${record}.all-env`, "utf8"),
    agentsEnv: () => readFileSync(`${record}.agents-env`, "utf8"),
    vars: () => readFileSync(`${record}.env`, "utf8"),
  }
}

describe("swarm claude", () => {
  test("takes a leading --name and passes everything else to claude", () => {
    expect(claudeArgv([])).toEqual({ args: [] })
    expect(claudeArgv(["--name", "lead", "-c", "--model", "opus"])).toEqual({ name: "lead", args: ["-c", "--model", "opus"] })
    expect(claudeArgv(["--name=lead", "--", "--name", "x"])).toEqual({ name: "lead", args: ["--name", "x"] })
    expect(() => claudeArgv(["--name"])).toThrow("takes a handle")
    expect(() => claudeArgv(["--name", "me"])).toThrow("not a valid agent handle")
  })

  test("starts claude with the scp channel, its name and the launcher's pid, and returns its exit code", async () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const lines: string[] = []
    expect(await claudeCommand(["--name", "lead", "-c"], { ...f.env, SCP_ROOT: "1" }, (line) => lines.push(line))).toBe(7)
    expect(f.args()).toBe(`${["-c", ...CHANNEL_FLAGS].join("\n")}\n`)
    expect(f.vars()).toBe(`lead\n${process.pid}\n\n`)
    expect(lines).toEqual([])
    // the root mark is consumed by a launcher that records its session: a foreground one never passes it on
    expect(f.allEnv()).not.toContain("SCP_ROOT=")
  }, 30_000)

  test("without --name, claude is asked to name itself with swarm name; --name, a system prompt of its own or manual join mode skip it", async () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const work = mkdtempSync(join(f.home, "lane-"))
    mkdirSync(join(work, ".git"))
    const prompt = `You are on the SCP network as claude-${work.split("/").at(-1)!.toLowerCase()}. Pick a short descriptive name for yourself with \`swarm name <name>\` when you know what you're working on.`
    expect(await claudeCommand(["-c"], f.env, () => {}, work)).toBe(7)
    expect(f.args()).toBe(`${["-c", ...CHANNEL_FLAGS, "--append-system-prompt", prompt].join("\n")}\n`)
    expect(await claudeCommand(["--name", "lead", "-c"], f.env, () => {}, work)).toBe(7)
    expect(f.args()).toBe(`${["-c", ...CHANNEL_FLAGS].join("\n")}\n`)
    expect(await claudeCommand(["--append-system-prompt", "mine"], f.env, () => {}, work)).toBe(7)
    expect(f.args()).toBe(`${["--append-system-prompt", "mine", ...CHANNEL_FLAGS].join("\n")}\n`)
    setJoinMode(f.env, "manual")
    expect(await claudeCommand([], f.env, () => {}, work)).toBe(7)
    expect(f.args()).toBe(`${CHANNEL_FLAGS.join("\n")}\n`)
  }, 30_000)

  test("refuses to start without a wake-capable scp mount, naming the fix; user, local and project scopes count", async () => {
    const none = fixture()
    expect(mountHint(none.env, none.home)).toContain("no scp MCP mount, so messages cannot wake this session; run swarm setup --write")
    await expect(claudeCommand([], none.env, () => {}, none.home)).rejects.toThrow("run swarm setup --write")
    const old = fixture(["mcp", "--harness", "claude"])
    expect(mountHint(old.env, old.home)).toContain("lacks --channels")
    await expect(claudeCommand([], old.env, () => {}, old.home)).rejects.toThrow("run swarm setup --write")
    expect(mountHint(fixture(["mcp", "--harness", "claude", "--channels"]).env)).toBeUndefined()
    const scp = { type: "stdio", command: "swarm", args: ["mcp", "--harness", "claude", "--channels"] }
    const local = fixture()
    writeFileSync(join(local.home, ".claude.json"), JSON.stringify({ projects: { [local.home]: { mcpServers: { scp } } } }))
    expect(mountHint(local.env, local.home)).toBeUndefined()
    const project = fixture()
    writeFileSync(join(project.home, ".mcp.json"), JSON.stringify({ mcpServers: { scp } }))
    expect(mountHint(project.env, project.home)).toBeUndefined()
    const lines: string[] = []
    expect(await claudeCommand(["--mcp-config", "mine.json"], none.env, (line) => lines.push(line), none.home)).toBe(7)
    expect(lines).toEqual([expect.stringContaining("using your --mcp-config")])
    await expect(claudeCommand(["--strict-mcp-config"], project.env, () => {}, project.home)).rejects.toThrow("drops the scp mount")
  }, 30_000)

  test("passes every claude argument through untouched, adding the channel before any -- so its variadic flag never takes a prompt", async () => {
    expect(claudeArgv(["--as", "local/lead", "--name", "x", "--model", "opus"])).toEqual({ name: "x", args: ["--model", "opus"] })
    expect(claudeArgv(["--model", "opus", "--name", "session"])).toEqual({ args: ["--model", "opus", "--name", "session"] })
    expect(claudeLaunchArgs(["fix the bug"], [])).toEqual(["fix the bug", ...CHANNEL_FLAGS])
    expect(claudeLaunchArgs(["--resume", "abc", "--", "-p"], [])).toEqual(["--resume", "abc", ...CHANNEL_FLAGS, "--", "-p"])
    expect(claudeLaunchArgs([CHANNEL_FLAGS[0]!, "server:mine", "server:scp"], [])).toEqual([CHANNEL_FLAGS[0]!, "server:mine", "server:scp"])
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const args = ["--continue", "--model", "opus", "--permission-mode", "plan", "--settings", "s.json", "--plugin-dir", "p", "hello there"]
    expect(await claudeCommand(["--name", "lead", "--", ...args], f.env, () => {})).toBe(7)
    expect(f.args()).toBe(`${[...args, ...CHANNEL_FLAGS].join("\n")}\n`)
  }, 30_000)

  test("--bg starts claude in the background with an scp mount claiming the name and the caller's grant, and prints its id and address", async () => {
    const mount = ["mcp", "--harness", "claude", "--channels"]
    const f = fixture(mount)
    const env = { ...f.env, SCP_NAME: "bgkid", SCP_GRANT: "krt_grant", SCP_LABELS: "lane=x", [CHANNELS_ENV]: "1" }
    const lines: string[] = []
    expect(await claudeCommand(["--bg"], env, () => {}, f.home, { out: (line) => lines.push(line) })).toBe(0)
    const args = f.args().trimEnd().split("\n")
    expect(args.slice(0, -1)).toEqual(["--bg", "--name", "bgkid", "--mcp-config"])
    expect(args.join(" ")).not.toContain(CHANNEL_FLAGS[0]!)
    expect(f.vars()).toBe("\n\n\n")
    const file = args.at(-1)!
    expect(statSync(file).mode & 0o777).toBe(0o600)
    expect(JSON.parse(readFileSync(file, "utf8"))).toEqual({
      mcpServers: {
        scp: { type: "stdio", command: "swarm", args: mount, env: { SCP_LABELS: "lane=x", SCP_NAME: "bgkid", SCP_GRANT: "krt_grant", SCP_UNDER: "" } },
      },
    })
    const link = join(bgDir(env), "1a2b3c4d.json")
    expect(lstatSync(link).isSymbolicLink() && join(bgDir(env), readlinkSync(link))).toBe(file)
    expect(lines).toEqual([expect.stringContaining("background session 1a2b3c4d is local/bgkid on SCP")])
  }, 30_000)

  test("a root mark saved in the configured mount reaches no session", () => {
    const f = fixture()
    const saved = { type: "stdio", command: "swarm", args: ["mcp", "--harness", "claude", "--channels"], env: { SCP_ROOT: "1" } }
    writeFileSync(join(f.home, ".claude.json"), JSON.stringify({ mcpServers: { scp: saved } }))
    const env = bgMount({ ...f.env, SCP_GRANT: "krt_spawn" }, "w1").env as Record<string, string>
    expect(env.SCP_ROOT).toBeUndefined()
    expect(env.SCP_GRANT).toBe("krt_spawn")
  })

  test("--bg keeps the user's prompt last, needs no mount and never passes a daemon's grant on", async () => {
    const f = fixture()
    expect(await claudeCommand(["--bg", "--name", "lead", "--", "fix it"], f.env, () => {}, f.home, { out: () => {} })).toBe(0)
    const args = f.args().trimEnd().split("\n")
    expect(args.slice(0, -1)).toEqual(["fix it", "--bg", "--name", "lead", "--mcp-config"])
    const scp = JSON.parse(readFileSync(args.at(-1)!, "utf8")).mcpServers.scp
    expect([scp.command, ...scp.args]).toEqual([...SELF, "mcp", "--harness", "claude", "--channels"])
    expect(scp.env).toEqual({ SCP_NAME: "lead", SCP_GRANT: "", SCP_UNDER: "" })
    expect(claudeArgv(["--", "--model", "opus", "--bg"])).toEqual({ bg: true, args: ["--model", "opus", "--bg"] })
    expect(claudeArgv(["--bg", "--name", "x", "--", "-p", "--", "--bg"])).toEqual({ name: "x", bg: true, args: ["-p", "--", "--bg"] })
    expect(claudeArgv(["--", "-p", "--", "--bg"])).toEqual({ args: ["-p", "--", "--bg"] })
  }, 30_000)

  test("attach --name renames the session's endpoint and the name its mount claims on resume, then runs claude attach", async () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const env = { ...f.env, SCP_GRANT: "krt_grant" }
    await claudeCommand(["--bg", "--name", "bgkid"], env, () => {}, f.home, { out: () => {} })
    const link = join(bgDir(env), "1a2b3c4d.json")
    const renamed: string[][] = []
    const rename = async (from: string, to: string) => {
      renamed.push([from, to])
      return to === "taken" ? 1 : 0
    }
    expect(await claudeCommand(["attach", "1a2b3c4d", "--name", "lead"], env, () => {}, f.home, { rename })).toBe(7)
    expect(f.args()).toBe("attach\n1a2b3c4d\n")
    expect(JSON.parse(readFileSync(link, "utf8")).mcpServers.scp.env).toEqual({ SCP_NAME: "lead", SCP_GRANT: "krt_grant", SCP_UNDER: "" })
    writeFileSync(join(f.home, "agents.json"), JSON.stringify([{ id: "1a2b3c4d", name: "lead", state: "working" }]))
    const lines: string[] = []
    expect(await claudeCommand(["attach", "lead", "--name=taken"], env, (line) => lines.push(line), f.home, { rename })).toBe(7)
    expect(f.args()).toBe("attach\nlead\n")
    expect(renamed).toEqual([
      ["bgkid", "lead"],
      ["lead", "taken"],
    ])
    expect(JSON.parse(readFileSync(link, "utf8")).mcpServers.scp.env.SCP_NAME).toBe("lead")
    expect(lines).toEqual(["swarm claude: local/lead keeps its name"])
    expect(await claudeCommand(["attach", "0f0f0f0f", "--name", "x"], env, (line) => lines.push(line), f.home, { rename })).toBe(7)
    expect(lines.at(-1)).toContain("was not started by swarm claude --bg --name")
    expect(existsSync(join(bgDir(env), "0f0f0f0f.json"))).toBe(false)
    // a session named like an id is attached by that name as typed, and the record of the lower-cased id is not touched
    writeFileSync(join(f.home, "agents.json"), JSON.stringify([{ id: "1a2b3c4d", name: "DEADBEEF", state: "working" }]))
    writeFileSync(join(bgDir(env), "deadbeef.json"), JSON.stringify({ mcpServers: { scp: { env: { SCP_NAME: "other" } } } }))
    expect(await claudeCommand(["attach", "DEADBEEF", "--name", "lead2"], env, () => {}, f.home, { rename })).toBe(7)
    expect(f.args()).toBe("attach\nDEADBEEF\n")
    expect(renamed.at(-1)).toEqual(["lead", "lead2"])
    // an id in upper case that names no session is its short id, passed on as typed
    expect(await claudeCommand(["attach", "1A2B3C4D", "--name", "lead3"], env, () => {}, f.home, { rename })).toBe(7)
    expect(f.args()).toBe("attach\n1A2B3C4D\n")
    expect(renamed.at(-1)).toEqual(["lead2", "lead3"])
    await expect(claudeCommand(["attach"], env, () => {}, f.home)).rejects.toThrow("takes a background session")
  }, 30_000)

  test("--bg --resume claims the name, grant and parent request the session's mount had, also when the resume forks a new id", async () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    // no wait for the started session to show in claude agents, which this fixture lists as stopped
    const caller = { ...f.env, SCP_NAME: "lead", SCP_GRANT: "krt_lead", SCP_CLAUDE_BG_CONFIRM_S: "0" }
    await claudeCommand(["--bg", "--name", "w1"], { ...f.env, SCP_GRANT: "krt_w1", SCP_UNDER: "local/lead" }, () => {}, f.home, { out: () => {} })
    const mountOf = () => JSON.parse(readFileSync(join(bgDir(caller), "1a2b3c4d.json"), "utf8")).mcpServers.scp.env
    const lines: string[] = []
    const session = "1a2b3c4d-0000-4000-8000-000000000000"
    writeFileSync(join(f.home, "agents.json"), JSON.stringify([{ id: "1a2b3c4d", sessionId: session, state: "stopped" }]))
    expect(await claudeCommand(["--bg", "--resume", session], caller, () => {}, f.home, { out: (line) => lines.push(line) })).toBe(0)
    expect(f.args().split("\n").slice(0, 5)).toEqual(["--resume", session, "--bg", "--name", "w1"])
    expect(mountOf()).toEqual({ SCP_NAME: "w1", SCP_GRANT: "krt_w1", SCP_UNDER: "local/lead", SCP_HARNESS_ORIGIN: session })
    expect(lines).toEqual([expect.stringContaining("is local/w1 on SCP")])
    await claudeCommand(["--bg", "--", "-r", `/t/${session}.jsonl`], { ...caller, SCP_HARNESS_ORIGIN: "stale" }, () => {}, f.home, { out: () => {} })
    expect(mountOf().SCP_HARNESS_ORIGIN).toBe(session)
    expect(f.allEnv()).not.toContain("SCP_HARNESS_ORIGIN")
    const forked = { mcpServers: { scp: { env: { SCP_NAME: "w2", SCP_GRANT: "krt_w2", SCP_UNDER: "" } } } }
    writeFileSync(join(bgDir(caller), "0f0f0f0f.json"), JSON.stringify(forked))
    await claudeCommand(["--bg", "--resume=0f0f0f0f"], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "w2", SCP_GRANT: "krt_w2", SCP_UNDER: "" })
    await claudeCommand(["--bg", "--name", "w3", "--resume", "0f0f0f0f"], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "w3", SCP_GRANT: "krt_w2", SCP_UNDER: "" })
    await claudeCommand(["--bg", "--resume", "deadbeef"], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "lead", SCP_GRANT: "krt_lead", SCP_UNDER: "" })
    const root = { mcpServers: { scp: { env: { SCP_NAME: "lead", SCP_GRANT: "krt_start", SCP_UNDER: "", SCP_ROOT: "1" } } } }
    writeFileSync(join(bgDir(caller), "0e0e0e0e.json"), JSON.stringify(root))
    await claudeCommand(["--bg", "--resume", "0e0e0e0e"], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "lead", SCP_GRANT: "krt_start", SCP_UNDER: "", SCP_ROOT: "1" })
    expect(f.allEnv()).not.toContain("SCP_ROOT")
    await claudeCommand(["--bg", "--resume=0f0f0f0f"], { ...caller, SCP_ROOT: "1" }, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "w2", SCP_GRANT: "krt_w2", SCP_UNDER: "" })
    writeFileSync(join(f.home, "agents.json"), JSON.stringify([{ id: "0f0f0f0f", sessionId: "0f0f0f0f-0000-4000-8000-000000000000", state: "stopped" }]))
    const transcript = "/home/u/.claude/projects/p/0f0f0f0f-0000-4000-8000-000000000000.jsonl"
    await claudeCommand(["--bg", "--resume", transcript], { ...caller, SCP_ROOT: "1", SCP_GRANT: "krt_start" }, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toMatchObject({ SCP_NAME: "w2", SCP_GRANT: "krt_w2", SCP_UNDER: "" })
    expect(mountOf().SCP_ROOT).toBeUndefined()
    expect(f.agentsEnv()).not.toContain("SCP_GRANT=")
    expect(f.agentsEnv()).not.toContain("SCP_ROOT=")
    // text that is no session id and only starts like the recorded session: the caller's own mount
    for (const other of ["0f0f0f0f-not-a-session", "0f0f0f0fzzzz"]) {
      await claudeCommand(["--bg", "--resume", other], caller, () => {}, f.home, { out: () => {} })
      expect(mountOf()).toMatchObject({ SCP_NAME: "lead", SCP_GRANT: "krt_lead" })
    }
    // an id in upper case is the listed session, and the origin the broker matches is written in lower case
    await claudeCommand(["--bg", "--resume", "0F0F0F0F-0000-4000-8000-000000000000"], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "w2", SCP_GRANT: "krt_w2", SCP_UNDER: "", SCP_HARNESS_ORIGIN: "0f0f0f0f-0000-4000-8000-000000000000" })
    await claudeCommand(["--bg", "--resume", "deadbeef"], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toMatchObject({ SCP_NAME: "lead", SCP_GRANT: "krt_lead" })
    await claudeCommand(["--bg", "--resume", "0F0F0F0F"], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "w2", SCP_GRANT: "krt_w2", SCP_UNDER: "" })
    // a session listed under a short id that is not its first characters, as a forking resume is: that record's mount, root mark included,
    // and claude gets the id in lower case, so the session's claims carry the origin its mount records
    const fork = "7a7a7a7a-0000-4000-8000-000000000000"
    const listed = [{ id: "0f0f0f0f", sessionId: "0f0f0f0f-0000-4000-8000-000000000000", state: "stopped" }]
    writeFileSync(join(f.home, "agents.json"), JSON.stringify([...listed, { id: "0e0e0e0e", sessionId: fork, state: "stopped" }]))
    await claudeCommand(["--bg", "--resume", fork.toUpperCase()], caller, () => {}, f.home, { out: () => {} })
    expect(mountOf()).toEqual({ SCP_NAME: "lead", SCP_GRANT: "krt_start", SCP_UNDER: "", SCP_ROOT: "1", SCP_HARNESS_ORIGIN: fork })
    expect(f.args().split("\n").slice(0, 2)).toEqual(["--resume", fork])
    writeFileSync(join(f.home, "agents.json"), JSON.stringify(listed))
    // a full id the listing leaves out whose first characters name a recorded mount: that mount may be its own, so no resume
    const stops = (target: string) =>
      expect(claudeCommand(["--bg", "--resume", target], caller, () => {}, f.home, { out: () => {} })).rejects.toThrow(
        "cannot tell which background session --resume names",
      )
    for (const other of ["/home/u/.claude/projects/p/0f0f0f0f-1111-4000-8000-000000000000.jsonl", "0f0f0f0f-1111-4000-8000-000000000000"]) await stops(other)
    // a full id the listing leaves out with no record under its first characters is a fresh session; a path not ending in .jsonl is no id
    for (const target of ["0d0d0d0d-1111-4000-8000-000000000000", "/tmp/0f0f0f0f-0000-4000-8000-000000000000/"]) {
      await claudeCommand(["--bg", "--resume", target], caller, () => {}, f.home, { out: () => {} })
      expect(mountOf()).toMatchObject({ SCP_NAME: "lead", SCP_GRANT: "krt_lead" })
    }
    // a record that exists but cannot be read, as while a rename rewrites it or a link whose target is gone, is no absent record: the resume stops
    symlinkSync("gone.json", join(bgDir(caller), "09090909.json"))
    for (const [short, text] of [
      ["0c0c0c0c", ""],
      ["0b0b0b0b", '{"mcpServers": {"scp": {"env"'],
      ["09090909", undefined],
    ] as const) {
      if (text !== undefined) writeFileSync(join(bgDir(caller), `${short}.json`), text)
      for (const target of [`${short}-1111-4000-8000-000000000000`, short]) await stops(target)
    }
    // with records here, a listing that fails stops the resume of a full id rather than giving it the caller's mount: no JSON list, or a list
    // with an unsuccessful exit
    const listing = join(f.home, "record.agents-env")
    rmSync(listing, { force: true })
    writeFileSync(join(f.home, "agents.status"), "1")
    for (const target of [transcript, "0f0f0f0f-0000-4000-8000-000000000000", "0a0a0a0a-1111-4000-8000-000000000000"]) await stops(target)
    expect(existsSync(listing)).toBe(true)
    writeFileSync(join(f.home, "agents.status"), "0")
    writeFileSync(join(f.home, "agents.json"), "not json")
    for (const target of [transcript, "0f0f0f0f-0000-4000-8000-000000000000"]) await stops(target)
    // with no record at all there is nothing to protect: a fresh session, and the listing, which would fail, is never run
    const empty = fixture(["mcp", "--harness", "claude", "--channels"])
    writeFileSync(join(empty.home, "agents.status"), "1")
    const fresh = { ...empty.env, SCP_NAME: "lead", SCP_GRANT: "krt_lead", SCP_CLAUDE_BG_CONFIRM_S: "0" }
    await claudeCommand(["--bg", "--resume", "0a0a0a0a-1111-4000-8000-000000000000"], fresh, () => {}, empty.home, { out: () => {} })
    expect(JSON.parse(readFileSync(join(bgDir(fresh), "1a2b3c4d.json"), "utf8")).mcpServers.scp.env).toMatchObject({
      SCP_NAME: "lead",
      SCP_GRANT: "krt_lead",
      SCP_HARNESS_ORIGIN: "0a0a0a0a-1111-4000-8000-000000000000",
    })
    expect(existsSync(join(empty.home, "record.agents-env"))).toBe(false)
  }, 30_000)

  test("--resume of a live background session attaches to it instead of starting a second claude", async () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const session = "1a2b3c4d-0000-4000-8000-000000000000"
    writeFileSync(join(f.home, "agents.json"), JSON.stringify([{ id: "1a2b3c4d", sessionId: session, pid: 1, state: "working" }]))
    const lines: string[] = []
    expect(await claudeCommand(["--", "--resume", session], f.env, (line) => lines.push(line), f.home)).toBe(7)
    expect(f.args()).toBe("attach\n1a2b3c4d\n")
    expect(lines).toEqual([expect.stringContaining("already woken through claude-inbox; attaching to it (claude attach 1a2b3c4d)")])
    // claude gets a resumed id in the lower case it lists, which its claims then carry as their origin
    expect(await claudeCommand(["--name", "lead", "-r", "0F0F0F0F-0000-4000-8000-000000000000"], f.env, () => {}, f.home)).toBe(7)
    expect(f.args()).toBe(`${["-r", "0f0f0f0f-0000-4000-8000-000000000000", ...CHANNEL_FLAGS].join("\n")}\n`)
    expect(resumeTarget(["--resume=abc"])).toBe("abc")
    expect(resumeTarget(["--resume", "--model", "x"])).toBeUndefined()
    expect(resumeTarget(["--", "--resume", "abc"])).toBeUndefined()
  }, 30_000)

  test("a shim takes channel pushes only when its harness's parent is the launcher named in the environment", () => {
    const parentOf = (pid: number) => (pid === 500 ? { ppid: 400, comm: "node" } : undefined)
    expect(launchedWithChannels({ [CHANNELS_ENV]: "400" }, () => 500, parentOf)).toBe(true)
    expect(launchedWithChannels({ [CHANNELS_ENV]: "401" }, () => 500, parentOf)).toBe(false)
    expect(launchedWithChannels({ [CHANNELS_ENV]: "1" }, () => 500, parentOf)).toBe(false)
    expect(launchedWithChannels({}, () => 500, parentOf)).toBe(false)
  })
})

test("Claude foreground and background launches clear inherited desktop and Cowork identity", async () => {
  for (const args of [["--root"], ["--root", "--bg"]]) {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const session = {
      CLAUDE_CODE_IS_COWORK: "1",
      CLAUDE_CODE_ENTRYPOINT: "claude-desktop",
      CLAUDE_CODE_MESSAGING_SOCKET: "/fake/socket",
      CLAUDE_CODE_MESSAGING_TOKEN: "fake-token",
      CLAUDE_CODE_SESSION_ID: "fake-session",
      CLAUDE_CODE_WORKSPACE_HOST_PATHS: "/fake/workspace",
    }
    const env = { ...f.env, ...session }
    await claudeCommand(args, env, () => {}, f.home, { out: () => {} })
    for (const key of Object.keys(session)) expect(f.allEnv()).not.toContain(`${key}=`)
  }
}, 30_000)

test("explicit parent stays in the background mount and resume arguments stay with claude", () => {
  const f = fixture()
  expect(bgMount({ ...f.env, SCP_UNDER: "me/vm/lead", SCP_GRANT: "" }, "worker").env).toMatchObject({
    SCP_NAME: "worker",
    SCP_UNDER: "me/vm/lead",
    SCP_GRANT: "",
  })
  expect(claudeArgv(["--under=me/vm/lead", "--bg", "--", "--resume", "session"])).toEqual({
    under: "me/vm/lead",
    bg: true,
    args: ["--resume", "session"],
  })
  expect(claudeArgv(["--", "--under", "prompt"])).toEqual({ args: ["--under", "prompt"] })
})

describe("the background mount under SCP_NATIVE=1", () => {
  function nativeSwarm(home: string, version = pkg.version): string {
    const bin = join(home, "native", "swarm")
    mkdirSync(join(home, "native"), { recursive: true })
    writeFileSync(bin, `#!/bin/sh\nprintf 'swarm ${version}\\n'\n`, { mode: 0o755 })
    return bin
  }

  test("runs the native swarm's mcp directly, with the user mount's words and env, told how this CLI starts", () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels", "--as", "kept"])
    const bin = nativeSwarm(f.home)
    const config = JSON.parse(readFileSync(join(f.home, ".claude.json"), "utf8"))
    config.mcpServers.scp.env = { A: "b", SCP_CLI_ARGV: '["/stale"]' }
    writeFileSync(join(f.home, ".claude.json"), JSON.stringify(config))
    const mount = bgMount({ ...f.env, SCP_NATIVE: "1", SCP_SWARM_BIN: bin }, "worker")
    expect(mount).toMatchObject({ type: "stdio", command: bin, args: ["mcp", "--harness", "claude", "--channels", "--as", "kept"] })
    expect(mount.env).toEqual({
      A: "b",
      SCP_NATIVE: "1",
      SCP_SWARM_BIN: bin,
      SCP_CLI_ARGV: JSON.stringify(SELF),
      SCP_NAME: "worker",
      SCP_UNDER: "",
      SCP_GRANT: "",
    })
    const bare = bgMount({ HOME: join(f.home, "nowhere"), SCP_NATIVE: "1", SCP_SWARM_BIN: bin }, undefined)
    expect([bare.command, bare.args]).toEqual([bin, ["mcp", "--harness", "claude", "--channels"]])
    const mcpOnly = bgMount({ ...f.env, SCP_NATIVE: "mcp", SCP_SWARM_BIN: bin }, "worker")
    expect([mcpOnly.command, (mcpOnly.env as Record<string, string>).SCP_NATIVE]).toEqual([bin, "mcp"])
  }, 30_000)

  test("without SCP_NATIVE, or without a matching native swarm, it is the node mount as before", () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const bin = nativeSwarm(f.home, "0.0.1")
    for (const env of [
      { ...f.env, SCP_SWARM_BIN: bin },
      { ...f.env, SCP_NATIVE: "1", SCP_SWARM_BIN: bin },
    ]) {
      const mount = bgMount(env, "worker")
      expect([mount.command, mount.args]).toEqual(["swarm", ["mcp", "--harness", "claude", "--channels"]])
      expect(Object.keys(mount.env as object)).not.toContain("SCP_CLI_ARGV")
    }
    const none = bgMount({ HOME: join(f.home, "nowhere"), SCP_NATIVE: "1", SCP_SWARM_BIN: bin }, undefined)
    expect([none.command, none.args]).toEqual([SELF[0], [...SELF.slice(1), "mcp", "--harness", "claude", "--channels"]])
  }, 30_000)

  test("under SCP_NATIVE=mcp a kept user mount that says SCP_NATIVE=1 gets mcp, also without a matching native swarm", () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const config = JSON.parse(readFileSync(join(f.home, ".claude.json"), "utf8"))
    config.mcpServers.scp.env = { A: "b", SCP_NATIVE: "1", SCP_CLI_ARGV: '["/old"]' }
    writeFileSync(join(f.home, ".claude.json"), JSON.stringify(config))
    const mount = bgMount({ ...f.env, SCP_NATIVE: "mcp", SCP_SWARM_BIN: join(f.home, "missing", "swarm") }, "worker")
    expect(mount.command).toBe("swarm")
    expect(mount.env).toMatchObject({ A: "b", SCP_NATIVE: "mcp", SCP_CLI_ARGV: '["/old"]' })
    expect((bgMount(f.env, "worker").env as Record<string, string>).SCP_NATIVE).toBe("1")
  }, 30_000)

  test("a user mount whose native swarm is gone runs this CLI's mount, without the native variables", () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels", "--as", "kept"])
    const config = JSON.parse(readFileSync(join(f.home, ".claude.json"), "utf8"))
    config.mcpServers.scp.command = join(f.home, "removed", "swarm")
    config.mcpServers.scp.env = { A: "b", SCP_NATIVE: "1", SCP_CLI_ARGV: '["/old"]' }
    writeFileSync(join(f.home, ".claude.json"), JSON.stringify(config))
    const mount = bgMount(f.env, "worker")
    expect([mount.command, mount.args]).toEqual([SELF[0], [...SELF.slice(1), "mcp", "--harness", "claude", "--channels", "--as", "kept"]])
    expect(mount.env).toEqual({ A: "b", SCP_NAME: "worker", SCP_UNDER: "", SCP_GRANT: "" })
  }, 30_000)

  test("a mount whose command is gone asks for setup again", () => {
    const f = fixture(["mcp", "--harness", "claude", "--channels"])
    const config = JSON.parse(readFileSync(join(f.home, ".claude.json"), "utf8"))
    config.mcpServers.scp.command = join(f.home, "removed", "swarm")
    writeFileSync(join(f.home, ".claude.json"), JSON.stringify(config))
    expect(mountHint(f.env, f.home)).toContain("which is gone (moved by an upgrade?); run swarm setup --write")
    config.mcpServers.scp.command = nativeSwarm(f.home)
    writeFileSync(join(f.home, ".claude.json"), JSON.stringify(config))
    expect(mountHint(f.env, f.home)).toBeUndefined()
  }, 30_000)
})
