import { afterAll, describe, expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { claudeDispatch, forkOrigin, type PsCommTable, relayIdentity } from "./identity"

const OLD = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b"
const NEW = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5c"
const START = "Thu-Oct-15-10:00:00-2026"

describe("forkOrigin", () => {
  test("is the session --resume names with --fork-session, by id or transcript path", () => {
    expect(forkOrigin(`claude --fork-session --resume ${OLD}`)).toBe(OLD)
    expect(forkOrigin(`claude -r ${OLD} --fork-session`)).toBe(OLD)
    expect(forkOrigin(`claude --resume=${OLD} --fork-session`)).toBe(OLD)
    expect(forkOrigin(`node /opt/claude --fork-session --resume /home/u/.claude/projects/p/${OLD}.jsonl`)).toBe(OLD)
  })

  test("is none without --fork-session, without a value, or for an invalid id", () => {
    expect(forkOrigin(`claude --resume ${OLD}`)).toBeUndefined()
    expect(forkOrigin("claude --fork-session --resume")).toBeUndefined()
    expect(forkOrigin("claude --fork-session --resume --verbose")).toBeUndefined()
    expect(forkOrigin("claude --fork-session --resume /tmp/.jsonl")).toBeUndefined()
    expect(forkOrigin(undefined)).toBeUndefined()
  })
})

describe("relayIdentity", () => {
  const claim = (args: string, harnessSession = NEW, env: Record<string, string> = {}, harnessOrigin?: string) =>
    relayIdentity({
      ...(harnessOrigin !== undefined ? { harnessOrigin } : {}),
      harness: "claude-code",
      fallbackHarness: "hook",
      cwd: "/work",
      env,
      harnessSession,
      harnessPid: () => 40,
      startOf: () => START,
      lineageOf: () => [],
      t3Hosted: () => false,
      psTable: (): PsCommTable => new Map([[40, { ppid: 1, start: START, args }]]),
    })

  test("a forked Claude Code harness claims the session it forks as its origin", () => {
    expect(claim(`claude --fork-session --resume ${OLD}`)).toMatchObject({ harness_session: NEW, harness_origin: OLD })
  })

  test("a background session its launcher resumed under a new id claims the resumed session as its origin", () => {
    expect(claim("claude bg-spare", NEW, {}, OLD)).toMatchObject({ harness_session: NEW, harness_origin: OLD })
    expect(claim("claude bg-spare", OLD, {}, OLD).harness_origin).toBeUndefined()
    expect(claim("claude bg-spare", NEW, {}, "-bad").harness_origin).toBeUndefined()
    expect(claim("claude bg-spare", NEW, { SCP_HARNESS_ORIGIN: OLD }).harness_origin).toBeUndefined()
  })

  test("a plain resume, or a fork of the session itself, claims no origin", () => {
    expect(claim(`claude --resume ${OLD}`).harness_origin).toBeUndefined()
    expect(claim(`claude --fork-session --resume ${NEW}`).harness_origin).toBeUndefined()
  })

  test("the background session a terminal session moved to claims a hand-off of its origin", () => {
    const fork = `claude --session-id ${NEW} --fork-session --resume ${OLD}`
    const moved = { CLAUDE_CODE_SESSION_KIND: "bg", CLAUDE_BG_SOURCE: "slash" }
    expect(claim(fork, NEW, moved)).toMatchObject({ harness_session: NEW, harness_origin: OLD, harness_handoff: true })
    expect(claim(`claude --resume ${OLD}`, NEW, moved).harness_handoff).toBeUndefined()
  })

  describe("with a Claude Code that keeps CLAUDE_CODE_SESSION_KIND and CLAUDE_BG_SOURCE from its hooks and shells", () => {
    const dirs: string[] = []
    afterAll(() => {
      for (const dir of dirs) rmSync(dir, { recursive: true, force: true })
    })
    const config = (dispatch: Record<string, unknown>, session = NEW) => {
      const dir = mkdtempSync(join(tmpdir(), "scp-claude-config-"))
      dirs.push(dir)
      mkdirSync(join(dir, "daemon"))
      const worker = { pid: 7, sessionId: session, dispatch: { short: session.slice(0, 8), sessionId: session, ...dispatch } }
      writeFileSync(join(dir, "daemon", "roster.json"), JSON.stringify({ proto: 1, workers: { [session.slice(0, 8)]: worker } }))
      return { CLAUDE_CONFIG_DIR: dir }
    }
    const moved = { mode: "resume", sessionId: OLD, fork: true }
    const fork = `claude --session-id ${NEW} --fork-session --resume ${OLD}`
    const spare = "claude bg-spare --bg-spare /tmp/cc-daemon/spare/a.claim.sock"

    test("a session /bg started fresh claims a hand-off of the session its command line forks", () => {
      expect(claim(fork, NEW, config({ source: "slash", launch: moved }))).toMatchObject({
        harness_session: NEW,
        harness_origin: OLD,
        harness_handoff: true,
      })
    })

    test("a session /bg moved into a waiting spare claims a hand-off of the session its dispatch resumes", () => {
      const transcript = { ...moved, sessionId: `/home/u/.claude/projects/p/${OLD}.jsonl` }
      expect(claim(spare, NEW, config({ source: "slash", launch: transcript }))).toMatchObject({
        harness_session: NEW,
        harness_origin: OLD,
        harness_handoff: true,
      })
    })

    test("a background fork dispatched from a shell, or a session the roster does not hold, is a parallel fork", () => {
      expect(claim(fork, NEW, config({ source: "shell", launch: moved })).harness_handoff).toBeUndefined()
      expect(claim(spare, NEW, config({ source: "shell", launch: moved }))).toMatchObject({ harness_origin: OLD })
      expect(claim(spare, NEW, config({ source: "shell", launch: moved })).harness_handoff).toBeUndefined()
      expect(claim(fork, NEW, config({ source: "slash", launch: moved }, OLD)).harness_handoff).toBeUndefined()
      expect(claim(spare, NEW, config({ source: "slash", launch: { ...moved, fork: false } })).harness_origin).toBeUndefined()
    })

    test("a terminal session takes nothing from the roster", () => {
      expect(claim(`claude --resume ${OLD}`, NEW, config({ source: "slash", launch: moved }))).not.toHaveProperty("harness_origin")
    })

    test("claudeDispatch reads $CLAUDE_CONFIG_DIR, else ~/.claude, and is none for a missing or malformed roster", () => {
      const env = config({ source: "slash", launch: moved })
      expect(claudeDispatch(env, NEW)).toEqual({ source: "slash", origin: OLD })
      const home = mkdtempSync(join(tmpdir(), "scp-claude-home-"))
      dirs.push(home)
      mkdirSync(join(home, ".claude"))
      expect(claudeDispatch({ HOME: home }, NEW)).toBeUndefined()
      rmSync(join(home, ".claude"), { recursive: true })
      writeFileSync(join(home, ".claude"), "")
      expect(claudeDispatch({ HOME: home }, NEW)).toBeUndefined()
      rmSync(join(home, ".claude"))
      mkdirSync(join(home, ".claude", "daemon"), { recursive: true })
      writeFileSync(join(home, ".claude", "daemon", "roster.json"), "{")
      expect(claudeDispatch({ HOME: home }, NEW)).toBeUndefined()
      writeFileSync(join(home, ".claude", "daemon", "roster.json"), JSON.stringify({ workers: { a: { sessionId: NEW, dispatch: { source: "slash" } } } }))
      expect(claudeDispatch({ HOME: home }, NEW)).toEqual({ source: "slash" })
      expect(claudeDispatch({}, NEW)).toBeUndefined()
    })
  })

  test("a fork run from a terminal, or started in the background by other means, is a parallel fork", () => {
    const fork = `claude --fork-session --resume ${OLD}`
    expect(claim(fork).harness_handoff).toBeUndefined()
    expect(claim(fork, NEW, { CLAUDE_CODE_SESSION_KIND: "bg" }).harness_handoff).toBeUndefined()
    expect(claim(fork, NEW, { CLAUDE_CODE_SESSION_KIND: "bg", CLAUDE_BG_SOURCE: "cli" }).harness_handoff).toBeUndefined()
  })
})

test("only a local full Claude Code identity opts into the second key", () => {
  const reads: number[] = []
  const input = {
    harness: "claude-code",
    fallbackHarness: "hook",
    cwd: "/work",
    env: {},
    harnessPid: () => 40,
    startOf: () => START,
    lineageOf: () => [],
    psTable: () => new Map(),
    readProcessKey: (pid: number) => {
      reads.push(pid)
      return "pid:40:u1"
    },
  }
  expect(relayIdentity(input)).toMatchObject({ process: `pid:40:${START}`, session: `pid:40:${START}`, process_key: "pid:40:u1" })
  expect(relayIdentity({ ...input, env: { SCP_SESSION: "custom" } }).session).toBe("env:custom")
  expect(relayIdentity({ ...input, harness: "codex" })).not.toHaveProperty("process_key")
  expect(relayIdentity({ ...input, env: { SCP_TRANSPORT: "cloud" } })).not.toHaveProperty("process_key")
  const bare = relayIdentity({ ...input, startOf: () => undefined })
  expect(bare.process).toBe("pid:40")
  expect(bare).not.toHaveProperty("process_key")
  expect(relayIdentity({ ...input, readProcessKey: () => undefined })).not.toHaveProperty("process_key")
  expect(reads).toEqual([40, 40])
})
