import { expect, test } from "bun:test"
import { chatEnvironment, chatInput, chatTurn } from "./obj-chat"
import table from "./side-chat-limits.json"
import { codexChatFlags, sideChatArgs, sideChatLimits } from "./side-chat-limits"
import { versions } from "./testing/side-chat"

test("only the supported session names select a program", () => {
  const claude = ["claude", "claude-code", "claude-cowork", "claude-desktop"]
  expect(table.flatMap((entry) => entry.names).sort()).toEqual([...claude, "codex", "opencode", "pi"])
  for (const [program, output] of Object.entries(versions)) {
    for (const name of program === "claude" ? claude : [program]) {
      expect(sideChatLimits(name, output)).toMatchObject({ program })
      expect(sideChatLimits(name, output)).toBe(sideChatLimits(program, output))
      for (const other of [name.toUpperCase(), `bin/${name}`, `${name}-extra`]) {
        expect(sideChatLimits(other, output)).toContain("Side chats are not available")
      }
    }
  }
})

for (const [program, output] of Object.entries(versions)) {
  test(`${program} needs a complete stable version at or above the floor`, () => {
    const floor = output.match(/\d+\.\d+\.\d+/)![0]
    const entry = table.find((item) => item.program === program)!
    expect(entry.floor).toBe(floor)
    expect(entry.tested).toContain(floor)
    const below = { claude: "2.1.336", codex: "0.177.0", opencode: "1.18.33", pi: "1.0.99" }[program]!
    const version = (value: string) => output.replace(floor, value)
    for (const valid of [...entry.tested, "10.0.0", "99.99.99"]) expect(sideChatLimits(program, ` \n${version(valid)}\r\n`)).toEqual(entry)
    for (const bad of [below, "99.0.0-rc.1", "99.0.0+build", "099.0.0", "99.0", "99.0.0.1"]) {
      expect(sideChatLimits(program, version(bad))).toContain(`need ${entry.label} ${floor} or newer`)
    }
    for (const bad of [null, "", `${output}\n${output}`, `\x1b[32m${output}\x1b[0m`, `other ${output}`, `${output} warning`]) {
      expect(sideChatLimits(program, bad)).toBe(
        `Side chats need ${entry.label} ${floor} or newer, but its version could not be read. Update it or send the agent a normal message.`,
      )
    }
    expect(sideChatLimits(program, version(below))).toBe(
      `Side chats need ${entry.label} ${floor} or newer (found ${below}). Update it or send the agent a normal message.`,
    )
  })
}

test("refusals show only short, plain harness names", () => {
  for (const name of ["grok", "agy", "muse", "other_1.2-3", "x".repeat(40)]) {
    expect(sideChatLimits(name, null)).toBe(`Side chats are not available for ${name} yet. Send the agent a normal message.`)
  }
  for (const name of ["", "x".repeat(41), "a/b", "one\ntwo", "a b"]) {
    expect(sideChatLimits(name, null)).toBe("Side chats are not available for this harness yet. Send the agent a normal message.")
  }
})

test("limits come before the prompt options on first and resumed turns", () => {
  const limits = ["--tools", ""]
  expect(sideChatArgs(["claude", "-p", "prompt"], limits)).toEqual([...limits, "-p", "prompt"])
  expect(sideChatArgs(["pi", "-p", "prompt"], ["--no-tools"])).toEqual(["--no-tools", "-p", "prompt"])
  expect(sideChatArgs(["opencode", "run", "prompt"], ["--pure"])).toEqual(["run", "--pure", "prompt"])
  for (const args of [["prompt"], ["resume", "id", "prompt"]]) {
    expect(sideChatArgs(["codex", "exec", ...args], ["--ignore-rules"])).toEqual(["exec", "--ignore-rules", ...args])
  }
})

test("invalid session ids stay out of resume arguments", () => {
  for (const harness of ["claude-code", "codex"]) {
    for (const id of ["-bad", "one two", "one/two"]) {
      const input = chatInput(JSON.stringify({ scp: 1, event: "chat", chat: "chat", endpoint: "endpoint", token: "token", session: id, harness }))
      const state = { forked: null, turns: [], seededSession: { family: "codex" as const, id } }
      expect(chatTurn(input, state, "", "question").argv).not.toContain(id)
      expect(chatTurn({ ...input, session: "valid" }, { ...state, forked: id }, "", "question").argv).not.toContain(id)
    }
  }
})

test("the launch environment removes every spelling of SCP_TOKEN and replaces the OpenCode configuration", () => {
  const env = { SCP_TOKEN: "a", scp_token: "b", ScP_ToKeN: "c", OPENCODE_CONFIG_CONTENT: "old", opencode_config_content: "other" }
  expect(chatEnvironment(env, "chat", { OPENCODE_CONFIG_CONTENT: "new" })).toEqual({ SCP_OBJ_CHAT: "chat", OPENCODE_CONFIG_CONTENT: "new" })
})

const flags = ["--ignore-rules", "--disable", "hooks"]
const list = ["--disable", "hooks", "mcp", "list", "--json"]

test("Codex checks an empty server list twice", async () => {
  const calls: string[][] = []
  expect(
    await codexChatFlags(flags, async (args) => {
      calls.push(args)
      return "[]"
    }),
  ).toEqual(flags)
  expect(calls).toEqual([list, list])
})

const configured = [
  { name: "one-1", enabled: true },
  { name: "_two", enabled: false },
]
const off = configured.map(({ name }) => ({ name, enabled: false }))

test("Codex verifies every server with the overrides used for exec", async () => {
  const calls: string[][] = []
  const overrides = ["-c", "mcp_servers.one-1.enabled=false", "-c", "mcp_servers._two.enabled=false"]
  expect(
    await codexChatFlags(flags, async (args) => {
      calls.push(args)
      return JSON.stringify(calls.length === 1 ? configured : off)
    }),
  ).toEqual([...flags, ...overrides])
  expect(calls).toEqual([list, ["--disable", "hooks", ...overrides, "mcp", "list", "--json"]])
})

test("Codex refuses unreadable lists, invalid names and servers not confirmed off", async () => {
  for (const bad of [null, "", "unreadable", "{}", "[null]", "[{}]", ...["", "a.b", "one two", "a/b"].map((name) => JSON.stringify([{ name }]))]) {
    expect(await codexChatFlags(flags, async () => bad)).toBeNull()
  }
  for (const second of [
    null,
    "unreadable",
    "[]",
    JSON.stringify(configured),
    JSON.stringify([...off, { name: "new" }]),
    JSON.stringify([...off, { name: "bad.name", enabled: false }]),
  ]) {
    const answers = [JSON.stringify(configured), second]
    expect(await codexChatFlags(flags, async () => answers.shift()!)).toBeNull()
  }
})
