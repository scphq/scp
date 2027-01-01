import { describe, expect, spyOn, test } from "bun:test"
import { existsSync, mkdtempSync, readFileSync, rmSync, symlinkSync, writeFileSync } from "node:fs"
import { type HookParams, RelayClient, startBroker, readOwnedFile } from "@scp-dev/broker"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { HOOK_ENV, hookCwd, hookHandler, hookProcs, procOptions, relayHookRpc, shrinkHook } from "./hook-rpc"
import { hookHarnessPid, processKey } from "./identity"

test("Windows hook cwd uses the first drive-absolute directory", () => {
  const env = { PWD: "D:\\pwd", HOME: "E:/home" }
  for (const [cwd, expected] of [
    ["\\\\server\\share\\x", env.PWD],
    ["\\x", env.PWD],
    ["/x", env.PWD],
    ["C:x", env.PWD],
    ["C:\\x", "C:\\x"],
    ["C:/x", "C:/x"],
  ] as const) {
    expect(hookCwd({ cwd, env }, "win32"), cwd).toBe(expected)
  }
  expect(hookCwd({ env: { ...env, PWD: "/pwd" } }, "win32")).toBe(env.HOME)
  expect(hookCwd({ env: { HOME: "\\home" } }, "win32")).toBe("/")
})

test("POSIX hook cwd uses the first absolute directory", () => {
  const env = { PWD: "/pwd", HOME: "/home" }
  for (const platform of ["linux", "darwin"] as const) {
    for (const [cwd, expected] of [
      ["/x", "/x"],
      ["//server/share/x", "//server/share/x"],
      ["\\\\server\\share\\x", env.PWD],
      ["\\x", env.PWD],
      ["C:x", env.PWD],
      ["C:\\x", env.PWD],
      ["C:/x", env.PWD],
      ["./x", env.PWD],
    ] as const) {
      expect(hookCwd({ cwd, env }, platform), cwd).toBe(expected)
    }
    expect(hookCwd({ env: { ...env, PWD: "pwd" } }, platform)).toBe(env.HOME)
    expect(hookCwd({ env: { HOME: "home" } }, platform)).toBe("/")
  }
})

const params = (): HookParams => ({ args: ["codex"], payload: {}, env: {}, origin: 1, ends: Date.now() + 1000, ppid: 30, procs: [] })
describe("thin hook client", () => {
  test("shared environment list covers every environment read on the hook path", () => {
    const shared = JSON.parse(readFileSync(new URL("../../spec/schema/broker/hook-env.json", import.meta.url), "utf8"))
    expect(shared).toEqual([...HOOK_ENV])
    for (const name of ["hooks.ts", "identity.ts", "hook-fast.ts", "cwd.ts"]) {
      const text = readFileSync(new URL(name, import.meta.url), "utf8")
      for (const [, key] of text.matchAll(/\benv\.([A-Z][A-Z0-9_]+)/g)) expect(shared).toContain(key)
    }
  })
  test("shrink preserves small payloads and clips Unicode strings and nested arrays", () => {
    const small = params()
    expect(shrinkHook(small)).toBe(small)
    const large = { ...small, payload: { text: "😀".repeat(90_000), nested: Array.from({ length: 100 }, () => ({ text: "a".repeat(9000) })) } }
    const shrunk = shrinkHook(large)
    expect(Array.from(shrunk.payload.text as string)).toHaveLength(1024)
    expect(shrunk.payload.nested as unknown[]).toHaveLength(64)
    expect(large.payload.nested).toHaveLength(100)
  })
  test("shrink uses the final scalar fallback without changing keys", () => {
    const input = { ...params(), payload: { ["key".repeat(90_000)]: { text: "long" }, keep: "value", number: 2, yes: true, nil: null, drop: [] } }
    expect(shrinkHook(input).payload).toEqual({ keep: "value", number: 2, yes: true, nil: null })
  })
  test("ancestry-derived harness keys match process-table derivation", () => {
    const table = new Map([
      [30, { ppid: 20, start: "shell", args: "sh -c hook" }],
      [20, { ppid: 10, start: "harness", args: "claude" }],
      [10, { ppid: 1, start: "launcher", args: "launcher" }],
      [1, { ppid: 0, start: "init", args: "init" }],
      [99, { ppid: 1, start: "unrelated", args: "other" }],
    ])
    for (const env of [{}, { CLAUDE_PID: "20" }, { OPENCODE_PID: "20" }, { SCP_HARNESS_PID: "10" }]) {
      const parent = { ppid: 20, comm: "/bin/sh" }
      const procs = hookProcs(30, env, table, parent)
      expect(procs.map((proc) => proc.pid)).toEqual([30, 20, 10, 1])
      const input = { ...params(), env, procs }
      for (const harness of ["claude-code", "opencode", "codex"]) {
        const pid = hookHarnessPid(env, harness, 30, () => parent)
        expect(procOptions(input).harnessPid(harness)).toBe(pid)
        expect(processKey(pid, procOptions(input).startOf)).toBe(processKey(pid, (pid) => table.get(pid)?.start))
      }
    }
  })
  test("a failed write never sends commit, and old brokers request no hook", async () => {
    for (const capable of [false, true])
      for (const printed of [false, true]) {
        const calls: string[] = []
        const client = {
          hello: async () => ({ capabilities: capable ? ["hook"] : [] }),
          onNotification: () => {},
          request: async (method: string) => {
            calls.push(method)
            return method === "hook" ? { stdout: "output", exit: 0, commit: "token" } : {}
          },
        } as unknown as RelayClient
        const reply = await relayHookRpc(
          client,
          params(),
          () => printed,
          () => {},
        )
        expect(calls).toEqual(capable ? (printed ? ["hook", "hook_commit"] : ["hook"]) : [])
        expect(reply === undefined).toBe(!capable)
      }
  })
})

test("server hooks use supplied process starts and confine file access", async () => {
  const root = mkdtempSync(join(tmpdir(), "hook-files-"))
  const dir = join(root, "state")
  let lookups = 0
  const broker = await startBroker({
    dir,
    idleMs: 0,
    hook: hookHandler(dir, dir),
    startOf: () => {
      lookups++
      return undefined
    },
  })
  try {
    const input: HookParams = {
      ...params(),
      args: ["codex"],
      payload: { hook_event_name: "PostToolUse", tool_name: "Read" },
      cwd: root,
      env: { SCP_NAME: "snapshot", SCP_SESSION: "snapshot", HOME: root, SCP_DIR: dir },
      ppid: process.pid,
      procs: [{ pid: process.pid, ppid: 1, start: "snapshot", args: "codex", comm: "codex" }],
    }
    const client = await RelayClient.connect(broker.socket)
    try {
      await relayHookRpc(
        client,
        input,
        () => true,
        () => {},
      )
    } finally {
      client.close()
    }
    expect(lookups).toBe(0)
    expect(broker.core.list().find((endpoint) => endpoint.address === "local/snapshot")?.harness).toBe("codex")
    for (const file of [join(dir, "conversation"), join(root, "outside")]) {
      const client = await RelayClient.connect(broker.socket)
      try {
        await relayHookRpc(
          client,
          { ...params(), args: ["agy"], payload: { conversationId: "session" }, env: { SCP_AGY_CONVERSATION_FILE: file } },
          () => true,
          () => {},
        )
      } finally {
        client.close()
      }
    }
    expect(readFileSync(join(dir, "conversation"), "utf8")).toBe("session")
    expect(existsSync(join(root, "outside"))).toBe(false)
    for (const file of [join(dir, "kimi-session"), join(root, "outside")]) {
      const client = await RelayClient.connect(broker.socket)
      try {
        await relayHookRpc(
          client,
          { ...params(), args: ["kimi"], payload: { session_id: "session_1" }, env: { SCP_KIMI_SESSION_FILE: file } },
          () => true,
          () => {},
        )
      } finally {
        client.close()
      }
    }
    expect(readFileSync(join(dir, "kimi-session"), "utf8")).toBe("session_1")
    expect(existsSync(join(root, "outside"))).toBe(false)
    writeFileSync(join(root, "regular"), "data")
    symlinkSync(join(root, "regular"), join(root, "link"))
    expect(readOwnedFile(join(root, "regular"))).toBe("data")
    expect(() => readOwnedFile(root)).toThrow()
    expect(() => readOwnedFile(join(root, "link"))).toThrow()
  } finally {
    await broker.stop()
    rmSync(root, { recursive: true, force: true })
  }
})

test.skipIf(!["darwin", "linux"].includes(process.platform))("direct hook fallback reads a hint only on Linux", async () => {
  const root = mkdtempSync(join(tmpdir(), "hook-direct-"))
  const dir = join(root, "state")
  const broker = await startBroker({ dir, idleMs: 0 })
  const claim = spyOn(broker.core, "claim")
  try {
    const entry = JSON.stringify(join(import.meta.dir, "hooks.ts"))
    const code = `import { relayHookCommand } from ${entry}; await relayHookCommand(["claude", "--no-inject"], () => {})`
    const child = Bun.spawn([process.execPath, "--no-env-file", "-e", code], {
      env: { PATH: process.env.PATH, HOME: root, SCP_DIR: dir, SCP_NAME: "direct", CLAUDECODE: "1", CLAUDE_PID: String(process.pid) },
      stdin: new Blob([JSON.stringify({ hook_event_name: "PostToolUse", tool_name: "Read" })]),
      stderr: "pipe",
    })
    expect(await child.exited, await new Response(child.stderr).text()).toBe(0)
    const literal = processKey(process.pid)
    const fields = claim.mock.calls[0]?.[0]
    expect(fields).toMatchObject({ process: literal, session: literal })
    if (process.platform === "darwin") expect(fields).not.toHaveProperty("process_key")
    else expect(fields).toHaveProperty("process_key", expect.any(String))
  } finally {
    claim.mockRestore()
    await broker.stop()
    rmSync(root, { recursive: true, force: true })
  }
})

test("only the direct hook contributes a process hint, keeping the legacy literal and RPC frame", async () => {
  const { runHook } = await import("./hooks")
  const { Readable } = await import("node:stream")
  const payload = { hook_event_name: "PostToolUse", tool_name: "Read", session_id: "one" }
  const start = "Mon-Jan-1-01:00:00-2024"
  const input = { ...params(), args: ["claude", "--no-inject"], payload, procs: [{ pid: 30, ppid: 1, start, args: "claude", comm: "claude" }] }
  const hellos: object[] = []
  const events: boolean[] = []
  let bound = false
  const client = {
    hello: async (params: object) => {
      hellos.push(params)
      await Promise.resolve()
      bound = true
      return {}
    },
    request: async (method: string) => {
      if (method === "event") events.push(bound)
      return {}
    },
    close: () => {},
  } as unknown as RelayClient
  for (const direct of [true, false]) {
    bound = false
    await runHook(input.args, {
      env: input.env,
      cwd: "/tmp",
      stdin: Readable.from([JSON.stringify(payload)]),
      connect: async () => client,
      ...procOptions(input),
      ...(direct ? { readProcessKey: (pid: number) => `pid:${pid}:u1704067200` } : {}),
    })
  }
  expect(events).toEqual([true, false])
  expect(hellos).toHaveLength(2)
  const process = `pid:30:${start}`
  expect(hellos[0]).toMatchObject({ transient: true, claim: { process, session: process, process_key: "pid:30:u1704067200" } })
  expect(hellos[1]).toMatchObject({ transient: true, claim: { process, session: process } })
  expect(hellos[1]).not.toHaveProperty("claim.process_key")
  expect(JSON.stringify(input)).not.toContain("process_key")
})
