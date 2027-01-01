import { readFileSync } from "node:fs"
import { homedir } from "node:os"
import { join } from "node:path"
import { CLI_NAME } from "@scp-dev/core"
import type { HookLaunch } from "./hooks"
import type { Env } from "./relay"

type Json = Record<string, unknown>

/** the launcher is the first command word, never an argument or a later shell command */
const WORD = String.raw`[^\s'";|&<>\x60$\\]*`
const QUOTED = String.raw`(?:[^']|'\\'')*`
const wordEnding = (ending: string) => `(?:${WORD}/${ending}|${ending}|'${QUOTED}/${ending}'|'${ending}')`
const GUARDED = new RegExp(`^\\[ -x (${WORD}|'${QUOTED}') \\] && exec \\1 `)
const OURS = new RegExp(
  `^(?:${wordEnding("scp-hook")}\\s+)?(?:${wordEnding(CLI_NAME)}\\s+hook(?:\\s|$)|${wordEnding("node")}\\s+(?:${WORD}/(?:@scp-dev|packages)/cli/dist/cli\\.js|'${QUOTED}/(?:@scp-dev|packages)/cli/dist/cli\\.js')\\s+hook\\s+[a-z][a-z0-9-]*(?:\\s|$))`,
)

function startsHook(command: string, prefix: string, platform: string): boolean {
  if (platform !== "win32") return command.startsWith(`${prefix} hook `)
  const fold = (text: string) => text.replace(/[A-Z]/g, (letter) => letter.toLowerCase())
  return command.startsWith(" hook ", prefix.length) && fold(command.slice(0, prefix.length)) === fold(prefix)
}

export const ours = (handler: unknown, prefixes: readonly string[], platform = process.platform) => {
  if (typeof handler !== "object" || handler === null) return false
  const full = String((handler as Json).command ?? "")
  const command = full.replace(GUARDED, "")
  return OURS.test(command) || prefixes.some((prefix) => startsHook(command, prefix, platform))
}

function settings(file: string, strict = false): Json {
  try {
    const bytes = readFileSync(file)
    const value = JSON.parse(strict ? new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes) : bytes.toString())
    if (value && typeof value === "object") return value
  } catch {}
  return {}
}

function hasHandler(groups: unknown, matches: (handler: Json) => boolean): boolean {
  return Array.isArray(groups) && groups.some((group) => Array.isArray(group?.hooks) && group.hooks.some((handler: Json) => handler && matches(handler)))
}

export function hasOurHooks(file: string, prefixes: readonly string[] = []): boolean {
  try {
    const { hooks } = settings(file)
    return !!hooks && typeof hooks === "object" && Object.values(hooks).some((groups) => hasHandler(groups, (handler) => ours(handler, prefixes)))
  } catch {
    return false
  }
}

export function claudeSettings(env: Env, project: string) {
  return {
    user: join(env.CLAUDE_CONFIG_DIR || join(env.HOME || homedir(), ".claude"), "settings.json"),
    project: join(project, ".claude", "settings.json"),
    local: join(project, ".claude", "settings.local.json"),
  }
}

/** `word` as one POSIX shell word */
export function shellQuote(word: string): string {
  return /^[A-Za-z0-9._/=@:+-]+$/.test(word) ? word : `'${word.replaceAll("'", "'\\''")}'`
}

/** the command starts of hooks of ours a launch may have written, with and without its native client */
export const launcherPrefixes = (launch: HookLaunch): string[] =>
  launch.launcher ? [launch.launcher, ...(launch.native ? [[launch.native, ...launch.launcher]] : [])].map((words) => words.map(shellQuote).join(" ")) : []

function claimPrefixes(env: Env): string[] {
  const script = process.argv[1]
  const prefixes = script ? [process.argv0, process.execPath].flatMap((node) => launcherPrefixes({ launcher: [node, script] })) : []
  if (env.SCP_CLI_ARGV) {
    try {
      const launcher: unknown = JSON.parse(env.SCP_CLI_ARGV)
      if (Array.isArray(launcher) && launcher[0] && launcher.every((word) => typeof word === "string")) prefixes.push(...launcherPrefixes({ launcher }))
    } catch {}
  }
  return prefixes
}

function claudeStart(handler: Json, prefixes: readonly string[], platform = process.platform): boolean {
  const { type, command } = handler
  if (type !== "command" || typeof command !== "string" || !ours(handler, prefixes, platform)) return false
  const plain = command.replace(GUARDED, "")
  const launcher = prefixes.find((prefix) => startsHook(plain, prefix, platform))
  const words = plain.slice(launcher?.length ?? 0).split(/\s+/)
  return words[words.indexOf("hook") + 1] === "claude" && !words.includes("--cowork-only")
}

export function claudeHooksInstalled(env: Env, project: string, platform = process.platform): boolean {
  const prefixes = claimPrefixes(env)
  let found = false
  for (const file of Object.values(claudeSettings(env, project))) {
    const { hooks, disableAllHooks } = settings(file, true)
    if (disableAllHooks === true) return false
    found ||= hasHandler((hooks as Json | undefined)?.SessionStart, (handler) => claudeStart(handler, prefixes, platform))
  }
  return found
}
