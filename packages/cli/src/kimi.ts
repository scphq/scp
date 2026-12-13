import { parse } from "smol-toml"
import { type KimiRule, ours } from "./hooks"

type Json = Record<string, unknown>

const isObject = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value)

const TABLE = /^\s*\[/
const HOOKS_TABLE = /^\s*\[\[\s*hooks\s*\]\]\s*(#[^\n]*)?$/
const BLANK = /^\s*(#[^\n]*)?$/
/** the keys Kimi takes in a hooks table */
const KEYS = new Set(["event", "matcher", "command", "timeout"])

/** `text` as a TOML basic string */
const tomlString = (text: string): string =>
  `"${text.replace(/[\\"\u0000-\u001f\u007f]/g, (c) => (c === "\\" || c === '"' ? `\\${c}` : `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`))}"`

const table = (rule: KimiRule, eol: string): string =>
  ["[[hooks]]", `event = ${tomlString(rule.event)}`, `command = ${tomlString(rule.command)}`, `timeout = ${rule.timeout}`, ""].join(eol)

/** `value` with every object's keys sorted, so two parses compare whatever their key order */
const sorted = (value: unknown): unknown =>
  Array.isArray(value)
    ? value.map(sorted)
    : isObject(value)
      ? Object.fromEntries(
          Object.keys(value)
            .sort()
            .map((key) => [key, sorted(value[key])]),
        )
      : value

/** a config.toml as parsed; the parser's own message quotes lines of the file, which holds API keys, so it is not passed on */
function document(text: string): Json {
  try {
    return parse(text) as Json
  } catch {
    throw new Error("it cannot be read as TOML")
  }
}

function hooksOf(config: Json): unknown[] {
  if (config.hooks === undefined) return []
  if (!Array.isArray(config.hooks)) throw new Error("its hooks key is not a list of tables")
  return config.hooks
}

/** the `[[hooks]]` tables of a Kimi config.toml; throws when the file is not TOML or its hooks key is not a list */
export const kimiHooks = (text: string): unknown[] => hooksOf(document(text))

/** whether a hooks table is one setup wrote: our command, and no key Kimi does not take */
export const kimiOurs = (rule: unknown, prefixes: readonly string[]): boolean =>
  isObject(rule) && Object.keys(rule).every((key) => KEYS.has(key)) && ours(rule, prefixes)

/**
 * A Kimi config.toml with `rules` as its only hooks of ours: each `[[hooks]]` table of ours is cut from the text, the rest is kept as
 * written, and `rules` go last. `removed` counts the tables cut. Throws when the result would not parse to exactly that, as with a
 * `hooks = [...]` array no table can follow.
 */
export function kimiHooksToml(existing: string | undefined, rules: KimiRule[], prefixes: readonly string[] = []): { text: string; removed: number } {
  const before = document(existing ?? "")
  const had = hooksOf(before)
  const lines = (existing ?? "").split("\n")
  const crlf = lines.length > 1 && lines[0]!.endsWith("\r")
  const eol = crlf ? "\r\n" : "\n"
  const kept: string[] = []
  let removed = 0
  for (let at = 0; at < lines.length; ) {
    if (!HOOKS_TABLE.test(lines[at]!)) {
      kept.push(lines[at++]!)
      continue
    }
    let end = at + 1
    while (end < lines.length && !TABLE.test(lines[end]!)) end++
    let last = end
    while (last > at + 1 && BLANK.test(lines[last - 1]!)) last--
    let cut = false
    try {
      const found = kimiHooks(`${lines.slice(at, last).join("\n")}\n`)
      cut = found.length > 0 && found.every((rule) => kimiOurs(rule, prefixes))
    } catch {}
    if (cut) {
      removed++
      if (crlf && kept.at(-1) === "\r") kept.pop()
    }
    kept.push(...lines.slice(cut ? last : at, end))
    at = end
  }
  let rest = removed ? kept.join("\n") : (existing ?? "")
  if (!crlf) rest = rest.trimEnd()
  if (rest && !rest.endsWith("\n")) rest += rest.endsWith("\r") ? "\n" : eol
  const tables = rules.map((rule) => table(rule, eol)).join(eol)
  const next = [rest, tables].filter(Boolean).join(eol)
  const hooks = [...had.filter((rule) => !kimiOurs(rule, prefixes)), ...rules]
  const { hooks: _had, ...others } = before
  const wanted = hooks.length || (before.hooks !== undefined && !had.length) ? { ...others, hooks } : others
  let after: unknown
  try {
    after = parse(next)
  } catch {}
  if (JSON.stringify(sorted(after)) !== JSON.stringify(sorted(wanted))) throw new Error("its [[hooks]] tables cannot be edited in place")
  return { text: next, removed }
}
