import { expect, test } from "bun:test"
import { launch, session, source } from "./testing/side-chat"

const EXPECTED = {
  claude: ["--restricted", "--strict-mcp-config", "--tools", ""],
  codex: [
    "-c",
    'default_permissions="{name}"',
    "-c",
    'permissions.{name}.filesystem={":root"="deny"}',
    "-c",
    'approval_policy="never"',
    "--ignore-rules",
    "--disable",
    "hooks",
    "--disable",
    "apps",
    "--disable",
    "plugins",
    "-c",
    'web_search="disabled"',
    "-c",
    'shell_environment_policy.inherit="core"',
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
    "mcp_servers.fixture.enabled=false",
  ],
  opencode: ["--pure", "--agent", "{name}"],
  pi: ["--no-tools", "--no-mcp", "--no-extensions"],
}

const questions = ["--help", "--version"]
const secrets = {
  SCP_TOKEN: "token",
  SCP_OBJ_PROVIDER_SECRET: "provider",
  SCP_OBJECTIVES_SECRET: "objectives",
  SCP_OBJECTIVES_SECRET_ENV: "CUSTOM_SECRET",
  Custom_Secret: "configured",
  JUDGE_API_KEY: "judge",
  SCP_JUDGE_KEY: "policy",
  SCP_MACHINE_WAKE_SECRET: "wake",
  SCP_WAKE_TICKET: "ticket",
}
for (const program of ["claude", "codex", "opencode", "pi"] as const) {
  const cases = program === "claude" ? (["fork", "seeded", "fallback"] as const) : (["seeded"] as const)
  for (const mode of cases) {
    test(`${program} ${mode} side chat limits the first and later turns`, async () => {
      const { runs, replies } = await launch(mode === "fork" ? "claude-code" : program, {
        questions,
        env: { ...secrets, OPENROUTER_API_KEY: "login" },
        mode: mode === "fallback" ? "fork" : mode,
        failFork: mode === "fallback",
      })
      for (const { names } of runs) {
        for (const name of Object.keys(secrets)) expect(names).not.toContain(name)
        expect(names).toContain("OPENROUTER_API_KEY")
      }
      const turns = runs.filter(({ argv }) => argv[0] !== "--version" && !argv.includes("mcp"))
      expect(turns).toHaveLength(2)
      for (const [i, { argv }] of turns.entries()) {
        const question = questions[i]!
        const args = argv.filter((arg) => arg.includes(question))
        expect(args.length).toBeGreaterThan(0)
        expect(argv).not.toContain(question)
        for (const arg of args) expect(arg).not.toStartWith("-")
      }
      const names = new Set<string>()
      for (const [i, { argv, config }] of turns.entries()) {
        const name = program === "opencode" ? argv[argv.indexOf("--agent") + 1] : argv[2]?.match(/^default_permissions="([\w-]+)"$/)?.[1]
        const flags = EXPECTED[program].map((arg) => arg.replace("{name}", name ?? ""))
        const start = program === "codex" || program === "opencode" ? 1 : 0
        expect(argv.slice(start, start + flags.length)).toEqual(flags)
        if (program === "claude" || program === "codex") {
          expect(argv.indexOf("--")).toBe(argv.length - 2)
          expect(argv.at(-1)!).toEndWith(`Person: ${questions[i]}`)
        }
        if (program === "codex" || program === "opencode") {
          expect(name).toBeTruthy()
          names.add(name!)
        }
        if (program === "codex") {
          expect(argv[0]).toBe("exec")
          if (i) expect(argv[1 + flags.length]).toBe("resume")
          const checks = runs.slice(4 * i + 1, 4 * i + 3)
          const list = flags.filter((flag) => flag !== "--ignore-rules")
          expect(checks.map((run) => run.argv)).toEqual([list.slice(0, -2), list].map((args) => [...args, "mcp", "list", "--json"]))
        }
        if (program === "claude") {
          expect(argv[flags.length]).toBe("-p")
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
          expect(argv[0]).toBe("run")
          expect(JSON.parse(config!).agent[name!]).toMatchObject({ mode: "primary", permission: { "*": "deny" } })
        }
      }
      if (program === "opencode" || program === "codex") expect(names.size).toBe(2)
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
