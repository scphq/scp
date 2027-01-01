import { expect, test } from "bun:test"
import { launch, session, source } from "./testing/side-chat"

const EXPECTED = {
  claude: ["--restricted", "--strict-mcp-config", "--tools", ""],
  codex: [
    "--ignore-rules",
    "--disable",
    "hooks",
    "--disable",
    "apps",
    "--disable",
    "plugins",
    "--disable",
    "shell_tool",
    "--disable",
    "unified_exec",
    "--disable",
    "multi_agent",
    "--disable",
    "goals",
    "--disable",
    "view_image",
    "-c",
    'default_permissions="scp"',
    "-c",
    'permissions.scp.filesystem={":root"="deny"}',
    "-c",
    'approval_policy="never"',
    "-c",
    'web_search="disabled"',
    "-c",
    'shell_environment_policy.inherit="core"',
    "-c",
    "mcp_servers.fixture.enabled=false",
  ],
  opencode: ["--pure", "--agent"],
  pi: ["--no-tools", "--no-mcp", "--no-extensions"],
}

const questions = ["--help", "--version"]
for (const program of ["claude", "codex", "opencode", "pi"] as const) {
  const cases = program === "claude" ? (["fork", "seeded", "fallback"] as const) : (["seeded"] as const)
  for (const mode of cases) {
    test(`${program} ${mode} side chat limits the first and later turns`, async () => {
      const { runs, replies } = await launch(mode === "fork" ? "claude-code" : program, {
        questions,
        mode: mode === "fallback" ? "fork" : mode,
        failFork: mode === "fallback",
      })
      const turns = runs.filter(({ argv }) => argv[0] !== "--version" && !argv.includes("mcp"))
      expect(turns).toHaveLength(2)
      for (const [i, { argv }] of turns.entries()) {
        const question = questions[i]!
        const args = argv.filter((arg) => arg.includes(question))
        expect(args.length).toBeGreaterThan(0)
        expect(argv).not.toContain(question)
        for (const arg of args) expect(arg).not.toStartWith("-")
      }
      const agents = new Set<string>()
      for (const [i, { argv, config }] of turns.entries()) {
        const flags = EXPECTED[program]
        for (let j = 0; j < flags.length; j++) {
          const flag = flags[j]!
          const value = flags[j + 1]
          if (value !== undefined && !value.startsWith("-")) {
            expect(
              argv.some((arg, k) => arg === flag && argv[k + 1] === value),
              `${flag} ${value} in ${JSON.stringify(argv)}`,
            ).toBe(true)
            j++
          } else expect(argv).toContain(flag)
        }
        if (program === "claude") {
          for (const flag of flags) expect(argv.indexOf(flag)).toBeLessThan(argv.indexOf("-p"))
          const fork = mode === "fork" || (mode === "fallback" && i === 0)
          expect(argv.includes("--fork-session")).toBe(fork && i === 0)
          expect(argv.includes("--resume")).toBe(fork)
          if (fork) expect(argv[argv.indexOf("--resume") + 1]).toBe(i ? session : source)
        }
        if (program === "codex" && i) {
          expect(argv).toContain("resume")
          expect(argv).toContain(session)
        }
        if (program === "opencode") {
          const name = argv[argv.indexOf("--agent") + 1]!
          expect(JSON.parse(config!).agent[name]).toMatchObject({ mode: "primary", permission: { "*": "deny" } })
          agents.add(name)
        }
      }
      if (program === "opencode") expect(agents.size).toBe(2)
      for (const run of runs) expect(run.names).not.toContain("SCP_TOKEN")
      const steps = runs.map(({ argv }) => {
        if (argv[0] === "--version") return "version"
        if (argv.includes("mcp")) {
          expect(argv).toContain("list")
          expect(argv).toContain("--json")
          return argv.some((arg) => arg.startsWith("mcp_servers.fixture.")) ? "verify" : "list"
        }
        return "launch"
      })
      const step: typeof steps = program === "codex" ? ["version", "list", "verify", "launch"] : ["version", "launch"]
      expect(steps).toEqual([...step, ...step])
      expect(replies).toEqual([mode === "fallback" ? "The chat could not answer this turn." : "answer", "answer"])
    }, 20_000)
  }
}
