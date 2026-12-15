import { existsSync, readFileSync, statSync } from "node:fs"
import { dirname, join } from "node:path"
import { CLI_NAME } from "@scp-dev/core"
import { parse } from "smol-toml"
import { checkSurrogates, hookClient, type hookEntries, ours, shellWords } from "./hooks"

type Json = Record<string, unknown>
type Group = Json & { hooks?: Json[] }
type Entries = ReturnType<typeof hookEntries>

const object = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value)

export const CODEX_ACTION = `Run \`codex\` interactively once and choose "Trust all and continue" at "Hooks need review" (or approve the ${CLI_NAME} hooks in /hooks).`
const REVIEW = [`Codex will skip new or changed ${CLI_NAME} hooks until reviewed.`, CODEX_ACTION]

export function codexHookConfig(userHooks: string) {
  const file = join(dirname(userHooks), "config.toml")
  let bytes: Buffer | undefined
  try {
    if (statSync(file, { throwIfNoEntry: false })) bytes = readFileSync(file)
    const config: Json = bytes ? parse(bytes.toString("utf8")) : {}
    return { bytes, config, disabled: object(config.features) && config.features.hooks === false }
  } catch {
    return { bytes, config: undefined, disabled: false }
  }
}

const MATCHERS = new Set([
  "PreToolUse",
  "PermissionRequest",
  "PostToolUse",
  "PreCompact",
  "PostCompact",
  "SessionStart",
  "SessionEnd",
  "SubagentStart",
  "SubagentStop",
])
const EVENTS = new Set([...MATCHERS, "PreModelRequest", "PostModelRequest", "UserPromptSubmit", "Stop", "Interrupt"])
const CONTEXT = new Set(["PreToolUse", "PostToolUse", "SessionStart", "UserPromptSubmit", "SubagentStart"])

/** Codex fingerprints one normalized declaration, independently of its slot and siblings. */
function declaration(event: string, group: Group, handler: Json): Json {
  const short = event === "SessionEnd" || event === "Interrupt"
  const timeout = handler.timeout ?? (short ? 1 : 600)
  const windows = handler.commandWindows ?? handler.command_windows
  return {
    event,
    matcher: MATCHERS.has(event) ? (group.matcher ?? undefined) : undefined,
    type: handler.type,
    command: process.platform === "win32" ? (windows ?? handler.command) : handler.command,
    timeout: typeof timeout === "number" ? Math.min(short ? 3 : Infinity, Math.max(1, timeout)) : timeout,
    async: handler.async ?? false,
    statusMessage: handler.statusMessage ?? undefined,
    onFailure: handler.onFailure ?? undefined,
    additionalContextLimit: CONTEXT.has(event) ? (handler.additionalContextLimit ?? 2500) : undefined,
  }
}

const changed = (before: Json, after: Json) => Object.keys(after).filter((key) => before[key] !== after[key])

function owned(handler: Json, prefixes: readonly string[], where: string): boolean {
  if (handler.type !== "command") return false
  const { command } = handler
  if (typeof command !== "string") throw new Error(`invalid hook command at ${where}`)
  const windows = handler.commandWindows ?? handler.command_windows
  const ambiguous = (text: string) => new Error(`ambiguous ${CLI_NAME} hook ownership at ${where}: ${text}`)
  if ("commandWindows" in handler && "command_windows" in handler) throw ambiguous(command)
  function belongs(text: string) {
    const guarded = hookClient(text)?.guarded
    const plain = guarded ? text.slice(text.lastIndexOf(" || exec ") + " || exec ".length) : text
    if (!ours({ command: text }, prefixes) && !ours({ command: plain }, prefixes)) return false
    const words = shellWords(plain)
    const start = words?.findIndex((word) => !word.quoted && word.text === "hook") ?? -1
    if (!words || start < 1 || start > 3 || (!guarded && text.startsWith("["))) throw ambiguous(text)
    const args = words
      .slice(start)
      .map((word) => word.text)
      .join(" ")
    if (!/^hook (?:codex|claude)(?: --cowork-only)?(?: --subagent)?(?: --block-stop-on-unread)?(?: --push-wait \d+)?$/.test(args)) throw ambiguous(text)
    return true
  }
  const mine = belongs(command)
  if (windows != null && (typeof windows !== "string" || belongs(windows) !== mine)) throw ambiguous(`${command} (commandWindows: ${String(windows)})`)
  return mine
}

type Slot = { group: number; index: number; fields: Json }
const slot = (s: Slot) => `${s.group}:${s.index}`

function slots(event: string, groups: Group[], prefixes: readonly string[]): Slot[] {
  const result: Slot[] = []
  for (const [g, group] of groups.entries()) {
    if (!object(group) || (group.hooks !== undefined && !Array.isArray(group.hooks)) || (group.matcher != null && typeof group.matcher !== "string"))
      throw new Error(`invalid hook group at ${event} ${g}`)
    for (const [i, handler] of (group.hooks ?? []).entries()) {
      if (!object(handler)) throw new Error(`invalid handler at ${event} ${g}:${i}`)
      if (owned(handler, prefixes, `${event} ${g}:${i}`)) result.push({ group: g, index: i, fields: declaration(event, group, handler) })
    }
  }
  return result
}

export function codexCommands(hooks: unknown, prefixes: readonly string[]): string[] {
  if (!object(hooks)) return []
  return Object.entries(hooks).flatMap(([event, groups]) =>
    EVENTS.has(event) && Array.isArray(groups) ? slots(event, groups, prefixes).map((s) => s.fields.command as string) : [],
  )
}

/** Each generated Codex event has one matcherless command. Only owned suffixes may shrink. */
function mergeEvent(event: string, groups: Group[], before: Slot[], desired: Group | undefined) {
  const want = desired && declaration(event, desired, desired.hooks![0]!)
  const keep =
    want &&
    (before.find((s) => !changed(s.fields, want).length) ??
      before.find((s, i) => {
        const length = groups[s.group]!.hooks!.length
        return s.index === length - 1 && before[i - 1]?.group !== s.group && (length === 1 || s.fields.matcher === want.matcher)
      }) ??
      before[0])
  const manual: number[] = []
  const result = groups.slice()
  for (let g = groups.length - 1; g >= 0; g--) {
    const mine = before.filter((s) => s.group === g)
    if (!mine.length) continue
    const group = groups[g]!
    const handlers = group.hooks!
    const remove = mine.filter((s) => s !== keep)
    const length = handlers.length - remove.length
    if (!length) {
      if (g === result.length - 1) result.pop()
      else result[g] = { hooks: [] }
      continue
    }
    const fields = keep?.group === g && want ? changed(keep.fields, want) : []
    if (remove.some((s) => s.index < length) || (fields.includes("matcher") && length > 1)) {
      manual.unshift(g)
      continue
    }
    if (!fields.length && !remove.length) continue
    const hooks = handlers.slice(0, length)
    if (fields.length) hooks[keep!.index] = desired!.hooks![0]!
    result[g] = { ...group, hooks }
    if (fields.includes("matcher")) delete result[g]!.matcher
  }
  if (desired && !keep) result.push(desired)
  return { result, manual }
}

export function codexHookChanges(before: Slot[], after: Slot[], manual: number[]) {
  const old = new Map(before.map((s) => [slot(s), s]))
  const details: string[] = []
  for (const next of after) {
    const key = slot(next)
    const previous = old.get(key) ?? before.find((s) => old.has(slot(s)) && !changed(s.fields, next.fields).length)
    if (!previous) details.push(`new -> ${key}`)
    else {
      old.delete(slot(previous))
      const fields = changed(previous.fields, next.fields)
      if (slot(previous) !== key || fields.length) details.push(`${slot(previous)} -> ${key}${fields.length ? ` (${fields.join(", ")})` : ""}`)
    }
  }
  const breaking = details.length > 0
  if (old.size) details.push(`removed ${[...old.keys()].join(", ")}`)
  for (const g of manual) details.push(`manual review needed for group ${g} (left unchanged to preserve other hooks)`)
  return { breaking, details }
}

function parseSettings(text: string): unknown {
  const settings: unknown = JSON.parse(text)
  checkSurrogates(text)
  // In valid JSON only a key can be followed by a colon.
  const objects: Set<string>[] = []
  for (const [token, quoted, colon] of text.matchAll(/[{}]|("(?:[^"\\]|\\.)*")(\s*:)?/g)) {
    if (token === "{") objects.push(new Set())
    else if (token === "}") objects.pop()
    else if (colon) {
      const key = JSON.parse(quoted!) as string
      const keys = objects.at(-1)!
      if (keys.has(key)) throw new Error(`duplicate key ${JSON.stringify(key)}`)
      keys.add(key)
    }
  }
  return settings
}

export function codexHooksUnchanged(file: string, original: string | undefined): boolean {
  return existsSync(file) ? original !== undefined && readFileSync(file).equals(Buffer.from(original)) : original === undefined
}

export function mergeCodexHooks(existing: string | undefined, entries: Entries, prefixes: readonly string[] = []) {
  const settings = existing === undefined ? {} : parseSettings(existing)
  if (!object(settings)) throw new Error("the settings file is not a JSON object")
  if (settings.hooks !== undefined && !object(settings.hooks)) throw new Error("its hooks key is not an object")
  const hooks = { ...settings.hooks }
  const lines: { text: string; manual: boolean }[] = []
  let breaking = false
  let edited = false
  for (const event of new Set([...Object.keys(hooks), ...Object.keys(entries)])) {
    if (!EVENTS.has(event)) continue
    const groups = Object.hasOwn(hooks, event) ? hooks[event] : []
    if (!Array.isArray(groups)) throw new Error(`invalid hook groups for ${event}`)
    const before = slots(event, groups, prefixes)
    const desired = Object.hasOwn(entries, event) ? entries[event]![0] : undefined
    if (!before.length && !desired) continue
    const merged = mergeEvent(event, groups, before, desired)
    const after = slots(event, merged.result, prefixes)
    const diff = codexHookChanges(before, after, merged.manual)
    if (diff.details.length) lines.push({ text: `${event}: ${diff.details.join("; ")}`, manual: merged.manual.length > 0 })
    breaking ||= diff.breaking
    if (groups.length === merged.result.length && groups.every((group, i) => group === merged.result[i])) continue
    edited = true
    if (merged.result.length) hooks[event] = merged.result
    else delete hooks[event]
  }
  const content = edited ? `${JSON.stringify({ ...settings, hooks }, null, 2)}\n` : existing
  return { original: existing, content, lines, manual: lines.some((line) => line.manual), review: breaking ? REVIEW : [] }
}
