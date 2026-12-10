import { parse } from "smol-toml"
import { type KimiRule, ours } from "./hooks"

type Json = Record<string, unknown>

const isObject = (value: unknown): value is Json => typeof value === "object" && value !== null && !Array.isArray(value)

const TABLE = /^\s*\[/
const HOOKS_TABLE = /^\s*\[\[\s*hooks\s*\]\]\s*(#[^\n]*)?$/
const BLANK = /^\s*(#[^\n]*)?$/

/** `text` as a TOML basic string */
const tomlString = (text: string): string =>
  `"${text.replace(/[\\"\u0000-\u001f\u007f]/g, (c) => (c === "\\" || c === '"' ? `\\${c}` : `\\u${c.charCodeAt(0).toString(16).padStart(4, "0")}`))}"`

const table = (rule: KimiRule): string => `[[hooks]]\nevent = ${tomlString(rule.event)}\ncommand = ${tomlString(rule.command)}\ntimeout = ${rule.timeout}\n`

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

/** the `[[hooks]]` tables of a Kimi config.toml; throws when the file is not TOML or its hooks key is not a list */
export function kimiHooks(text: string): unknown[] {
  const hooks = (parse(text) as Json).hooks
  if (hooks === undefined) return []
  if (!Array.isArray(hooks)) throw new Error("its hooks key is not a list of tables")
  return hooks
}

/**
 * A Kimi config.toml with `rules` as its only hooks of ours: each `[[hooks]]` table of ours is cut from the text, the rest is kept as
 * written, and `rules` go last. `removed` counts the tables cut. Throws when the result would not parse to exactly that, as with a
 * `hooks = [...]` array no table can follow.
 */
export function kimiHooksToml(existing: string | undefined, rules: KimiRule[], prefixes: readonly string[] = []): { text: string; removed: number } {
  const before = parse(existing ?? "") as Json
  const had = kimiHooks(existing ?? "")
  const lines = (existing ?? "").split("\n")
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
    let mine = false
    try {
      const found = kimiHooks(`${lines.slice(at, last).join("\n")}\n`)
      mine = found.length > 0 && found.every((rule) => ours(rule, prefixes))
    } catch {}
    if (mine) removed++
    kept.push(...lines.slice(mine ? last : at, end))
    at = end
  }
  const rest = removed ? kept.join("\n").trimEnd() : (existing ?? "").trimEnd()
  const text = [rest, rules.map(table).join("\n").trimEnd()].filter(Boolean).join("\n\n")
  const next = text ? `${text}\n` : ""
  const hooks = [...had.filter((rule) => !ours(rule, prefixes)), ...rules]
  const { hooks: _had, ...others } = before
  const wanted = hooks.length ? { ...others, hooks } : others
  let after: unknown
  try {
    after = parse(next)
  } catch {}
  if (JSON.stringify(sorted(after)) !== JSON.stringify(sorted(wanted))) throw new Error("its [[hooks]] tables cannot be edited in place")
  return { text: next, removed }
}
