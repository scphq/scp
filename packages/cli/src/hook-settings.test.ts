import { expect, test } from "bun:test"
import { mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { claudeHooksInstalled, launcherPrefixes, ours } from "./hook-settings"
import launchers from "./testing/fixtures/hook-launchers.json"

test("ours folds only ASCII launcher letters on Windows", () => {
  expect(launchers.length).toBeGreaterThan(0)
  for (const { name, command, launcher, win32, posix } of launchers) {
    const prefixes = launcherPrefixes({ launcher })
    expect(ours({ command }, prefixes, "win32"), name).toBe(win32)
    expect(ours({ command }, prefixes, "darwin"), name).toBe(posix)
    expect(ours({ command }, prefixes, "linux"), name).toBe(posix)
  }
})

test("claudeHooksInstalled reads the original words after the launcher", () => {
  expect(launchers.length).toBeGreaterThan(0)
  const project = mkdtempSync(join(tmpdir(), "hook-settings-"))
  try {
    for (const { name, command, launcher, win32, posix } of launchers) {
      const env = { CLAUDE_CONFIG_DIR: project, SCP_CLI_ARGV: JSON.stringify(launcher) }
      for (const [line, enabled] of [
        [command, true],
        [command.replace(" claude", " CLAUDE"), false],
        [`${command} --cowork-only`, false],
        [`${command} --COWORK-ONLY`, true],
      ] as const) {
        const hooks = { SessionStart: [{ hooks: [{ type: "command", command: line }] }] }
        writeFileSync(join(project, "settings.json"), JSON.stringify({ hooks }))
        expect(claudeHooksInstalled(env, project, "win32"), name).toBe(win32 && enabled)
        expect(claudeHooksInstalled(env, project, "linux"), name).toBe(posix && enabled)
      }
    }
  } finally {
    rmSync(project, { recursive: true, force: true })
  }
})
