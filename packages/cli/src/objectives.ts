import { CLI_NAME, linkKind, type ObjectivesClient } from "@scp-dev/core"
import { RelayUsage, type Values } from "./common"

/** `merge` asks the caller to read the item first and send the list field with `id` added or removed */
export type ObjCall = {
  method: string
  params: Record<string, unknown>
  merge?: { field: "initiatives"; id: string; remove: boolean }
  /** obj_watch for one item: the caller resolves its space and keeps that item's events */
  item?: string
  /** a close: the caller reads the item's kind, and a project or initiative gets a status instead of a state */
  close?: "done" | "canceled"
  /** a cycle named by alias: the caller resolves it to the cycle's id in the item's space */
  cycle?: "current" | "next"
}

export const OBJ_VERBS = ["obj", "space", "initiative", "cycle"] as const
export type ObjVerb = (typeof OBJ_VERBS)[number]

const USAGE: Record<ObjVerb, string> = {
  obj: `${CLI_NAME} obj takes new <title>, ls [query], show <item>, claim <item> [--release|--steal], set <item> <flags>, mv <item> <state>, close <item> [--canceled] [--comment text], comment <item> <text>, link <item> <url>|--blocks|--blocked-by|--related|--duplicate <item>, unlink <link or relation id>, update <item> --health on_track|at_risk|off_track <text>, watch [item|space], sub <item|space> [--off], inbox [--unread] [--read id,...|--read-all], wake <item> [note] [--fresh], pr-sync <space> [--once|--interval S] or import-ledger <ledger.md> [--roster roster.md] [--space S] [--roster-space S] [--repo name=owner/repo]... [--apply]`,
  space: `${CLI_NAME} space takes ls, new <slug> <KEY> [--name] [--access private|org_read|org_write], show <space>, set <space> <flags> or member <space> <principal> [--role admin|member|guest] [--tree] [--rm]`,
  initiative: `${CLI_NAME} initiative takes ls [query], new <title>, show <initiative>, set <initiative> <flags> or link <initiative> <project> [--rm]`,
  cycle: `${CLI_NAME} cycle takes ls <space>, new <space> <starts_on> <ends_on> [--name] or add <item> <cycle|current|next|none>`,
}

/** the flags each action takes, besides the identity ones */
const ITEM_FIELDS = ["title", "body", "state", "prio", "estimate", "due", "start", "target", "owner", "agent", "parent", "cycle", "label"] as const
const ACTION_FLAGS: Record<string, readonly string[]> = {
  "obj new": ["kind", "space", "status", ...ITEM_FIELDS],
  "obj ls": ["space", "view", "limit", "cursor", "all"],
  "obj show": ["comments", "links", "events", "children"],
  "obj claim": ["release", "steal"],
  "obj set": [...ITEM_FIELDS, "status", "if-version"],
  "obj mv": ["if-version"],
  "obj close": ["canceled", "comment"],
  "obj comment": ["reply-to"],
  "obj link": ["kind", "title", "blocks", "blocked-by", "related", "duplicate"],
  "obj unlink": [],
  "obj update": ["health"],
  "obj watch": [],
  "obj sub": ["off"],
  "obj inbox": ["unread", "read", "read-all", "limit", "cursor"],
  "obj import-ledger": ["space", "roster", "roster-space", "repo", "apply"],
  "obj wake": ["fresh"],
  "obj pr-sync": ["once", "interval"],
  "space ls": ["all"],
  "space new": ["name", "body", "access", "timezone", "org"],
  "space show": [],
  "space set": ["name", "body", "access", "timezone", "archived", "pr-source"],
  "space member": ["role", "tree", "rm"],
  "initiative ls": ["space", "limit", "cursor", "all"],
  "initiative new": ["space", "title", "body", "status", "prio", "owner", "target", "start", "label"],
  "initiative show": ["comments", "links", "events", "children"],
  "initiative set": ["title", "body", "status", "prio", "owner", "target", "start", "label", "if-version"],
  "initiative link": ["rm"],
  "cycle ls": [],
  "cycle new": ["name"],
  "cycle add": [],
}
export const OBJ_FLAGS = [
  "kind",
  "space",
  "state",
  "status",
  "prio",
  "estimate",
  "due",
  "start",
  "target",
  "owner",
  "agent",
  "parent",
  "cycle",
  "label",
  "body",
  "view",
  "cursor",
  "release",
  "steal",
  "if-version",
  "comments",
  "links",
  "events",
  "children",
  "canceled",
  "comment",
  "blocks",
  "blocked-by",
  "related",
  "duplicate",
  "health",
  "off",
  "unread",
  "read",
  "read-all",
  "access",
  "timezone",
  "org",
  "archived",
  "role",
  "roster",
  "roster-space",
  "repo",
  "apply",
  "fresh",
  "pr-source",
  "once",
  "interval",
] as const

const PRIORITIES: Record<string, number> = { none: 0, urgent: 1, high: 2, medium: 3, low: 4 }
const HEALTH = ["on_track", "at_risk", "off_track"]
const ACCESS = ["private", "org_read", "org_write"]
const ROLES = ["admin", "member", "guest"]
const KINDS = ["issue", "project", "initiative"]
const LINK_KINDS = ["pr", "commit", "release", "artifact", "doc", "attachment", "other"]
const DATE = /^\d{4}-\d{2}-\d{2}$/

/** a fresh idempotency key per mutating call, so a retried request is applied once */
export type ClientId = () => string

function text(values: Values, key: string): string | undefined {
  const value = values[key as keyof Values]
  return typeof value === "string" ? value : undefined
}

function oneOf(values: Values, key: string, allowed: string[]): string | undefined {
  const value = text(values, key)
  if (value !== undefined && !allowed.includes(value)) throw new RelayUsage(`--${key} takes ${allowed.join(", ")}`)
  return value
}

function count(value: string | undefined, flag: string): number | undefined {
  if (value === undefined) return undefined
  if (!/^\d{1,9}$/.test(value)) throw new RelayUsage(`--${flag} takes a whole number`)
  return Number(value)
}

function priority(value: string | undefined): number | undefined {
  if (value === undefined) return undefined
  const name = value.toLowerCase()
  if (Object.hasOwn(PRIORITIES, name)) return PRIORITIES[name]
  if (/^[0-4]$/.test(value)) return Number(value)
  throw new RelayUsage("--prio takes urgent, high, medium, low, none or 0 to 4")
}

function date(values: Values, key: string): string | null | undefined {
  const value = text(values, key)
  if (value === undefined) return undefined
  if (value === "none") return null
  if (!DATE.test(value)) throw new RelayUsage(`--${key} takes a date YYYY-MM-DD, or none`)
  return value
}

function nullable(value: string | undefined): string | null | undefined {
  return value === "none" ? null : value
}

function labels(value: string | undefined): Record<string, unknown> {
  if (value === undefined) return {}
  if (value === "none") return { labels: [] }
  return {
    labels: value
      .split(",")
      .map((name) => name.trim())
      .filter(Boolean),
  }
}

function defined(fields: Record<string, unknown>): Record<string, unknown> {
  return Object.fromEntries(Object.entries(fields).filter(([, value]) => value !== undefined))
}

/** the settable fields an item command's flags carry */
function itemFields(values: Values, kind: string | undefined): Record<string, unknown> {
  const status = text(values, "status")
  if (status !== undefined && kind === "issue") throw new RelayUsage("an issue has a --state, not a --status")
  return defined({
    title: text(values, "title"),
    body: text(values, "body"),
    state: text(values, "state"),
    status,
    priority: priority(text(values, "prio")),
    estimate: estimate(text(values, "estimate")),
    due: date(values, "due"),
    start_on: date(values, "start"),
    target_on: date(values, "target"),
    owner: nullable(text(values, "owner")),
    agent: nullable(text(values, "agent")),
    parent: nullable(text(values, "parent")),
    cycle: nullable(text(values, "cycle")),
    ...labels(text(values, "label")),
  })
}

function estimate(value: string | undefined): number | null | undefined {
  if (value === undefined) return undefined
  if (value === "none") return null
  if (!/^\d{1,6}(\.\d{1,3})?$/.test(value)) throw new RelayUsage("--estimate takes a number, or none")
  return Number(value)
}

function include(values: Values): Record<string, unknown> {
  const parts = [
    ...(values.children ? ["children"] : []),
    ...(values.comments ? ["comments"] : []),
    ...(values.links ? ["links", "relations"] : []),
    ...(values.events ? ["events"] : []),
  ]
  return parts.length ? { include: parts } : {}
}

const CYCLE_ALIASES = ["current", "next"]

/** marks a cycle alias in `set` (or a create's params) for the caller to resolve */
function aliased(call: ObjCall, fields: Record<string, unknown>): ObjCall {
  const cycle = fields.cycle
  return typeof cycle === "string" && CYCLE_ALIASES.includes(cycle) ? { ...call, cycle: cycle as "current" | "next" } : call
}

function versioned(values: Values): Record<string, unknown> {
  const version = count(text(values, "if-version"), "if-version")
  return version === undefined ? {} : { if_version: version }
}

/** a filter text and search words from `ls` words: `field:value` terms filter, other words search */
function query(words: string[]): Record<string, unknown> {
  if (!words.length) return {}
  return { filter: words.join(" ") }
}

function page(values: Values): Record<string, unknown> {
  return defined({ limit: count(text(values, "limit"), "limit"), cursor: text(values, "cursor") })
}

function needs(words: string[], least: number, most: number, usage: () => RelayUsage): void {
  if (words.length < least || words.length > most) throw usage()
}

/** whether a command's text comes from stdin: obj comment and obj update without one, or with - */
export function objReadsStdin(verb: string, words: string[]): boolean {
  return verb === "obj" && (words[0] === "comment" || words[0] === "update") && (words[2] === undefined || words[2] === "-")
}

/** the request an objectives command sends, checked before any connection */
export function objCall(verb: ObjVerb, values: Values, words: string[], clientId: ClientId): ObjCall {
  const usage = () => new RelayUsage(USAGE[verb])
  const [action = "ls", ...rest] = words
  const flags = ACTION_FLAGS[`${verb} ${action}`]
  if (!flags) throw usage()
  for (const key of OBJ_FLAGS)
    if (values[key] !== undefined && !flags.includes(key)) throw new RelayUsage(`${CLI_NAME} ${verb} ${action} does not take --${key}`)
  for (const key of ["name", "title", "limit", "all", "rm", "reply-to", "tree"] as const)
    if (values[key] !== undefined && !flags.includes(key)) throw new RelayUsage(`${CLI_NAME} ${verb} ${action} does not take --${key}`)
  const mutate = (method: string, params: Record<string, unknown>): ObjCall => ({ method, params: { ...params, client_id: clientId() } })
  switch (verb) {
    case "obj":
      return itemCommand(action, rest, values, usage, mutate)
    case "initiative":
      return initiativeCommand(action, rest, values, usage, mutate)
    case "space":
      return spaceCommand(action, rest, values, usage, mutate)
    case "cycle":
      return cycleCommand(action, rest, values, usage, mutate)
  }
}

type Mutate = (method: string, params: Record<string, unknown>) => ObjCall

function itemCommand(action: string, words: string[], values: Values, usage: () => RelayUsage, mutate: Mutate): ObjCall {
  const [item, second] = words
  switch (action) {
    case "new": {
      needs(words, 1, 1, usage)
      const kind = oneOf(values, "kind", KINDS) ?? "issue"
      const space = text(values, "space")
      const parent = text(values, "parent")
      if (!space && !parent) throw new RelayUsage(`${CLI_NAME} obj new needs --space or --parent`)
      if (kind === "initiative" && parent) throw new RelayUsage("an initiative has no parent")
      const fields = itemFields(values, kind)
      return aliased(mutate("obj_create", { ...(space ? { space } : {}), ...fields, kind, title: item }), fields)
    }
    case "ls": {
      const view = text(values, "view")
      const space = text(values, "space")
      return {
        method: "obj_items",
        params: { ...(space ? { space } : {}), ...(view ? { view } : {}), ...query(words), ...page(values), ...(values.all ? { include_archived: true } : {}) },
      }
    }
    case "show":
      needs(words, 1, 1, usage)
      return { method: "obj_get", params: { item, ...include(values) } }
    case "claim":
      needs(words, 1, 1, usage)
      if (values.release && values.steal) throw usage()
      return mutate("obj_claim", { item, ...(values.release ? { release: true } : {}), ...(values.steal ? { steal: true } : {}) })
    case "set": {
      needs(words, 1, 1, usage)
      const set = itemFields(values, undefined)
      if (!Object.keys(set).length) throw new RelayUsage(`${CLI_NAME} obj set needs a field flag, like --state, --prio or --owner`)
      return aliased(mutate("obj_update", { item, set, ...versioned(values) }), set)
    }
    case "mv":
      needs(words, 2, 2, usage)
      return mutate("obj_update", { item, set: { state: second }, ...versioned(values) })
    case "close": {
      needs(words, 1, 1, usage)
      const state = values.canceled ? "canceled" : "done"
      const close = { method: "obj_update", params: { item, set: { state } } }
      const comment = text(values, "comment")
      if (comment === undefined) return { ...mutate(close.method, close.params), close: state }
      return { ...mutate("obj_batch", { ops: [{ method: "obj_put", params: { type: "comment", item, body: comment } }, close] }), close: state }
    }
    case "comment": {
      needs(words, 2, 2, usage)
      const reply = text(values, "reply-to")
      return mutate("obj_put", { type: "comment", item, body: second, ...(reply ? { reply_to: reply } : {}) })
    }
    case "link":
      return linkCommand(words, values, usage, mutate)
    case "unlink": {
      needs(words, 1, 1, usage)
      const type = item!.startsWith("lnk_") ? "link" : item!.startsWith("rel_") ? "relation" : undefined
      if (!type) throw new RelayUsage(`${CLI_NAME} obj unlink takes a link (lnk_) or relation (rel_) id, as obj show --links shows them`)
      return mutate("obj_rm", { type, id: item })
    }
    case "update": {
      needs(words, 2, 2, usage)
      const health = oneOf(values, "health", HEALTH)
      if (!health) throw new RelayUsage(`${CLI_NAME} obj update needs --health on_track|at_risk|off_track`)
      return mutate("obj_put", { type: "update", item, health, body: second })
    }
    case "watch":
      needs(words, 0, 1, usage)
      if (item === undefined) return { method: "obj_watch", params: {} }
      return isSpace(item) ? { method: "obj_watch", params: { spaces: [item] } } : { method: "obj_watch", params: {}, item }
    case "sub":
      needs(words, 1, 1, usage)
      return mutate("obj_subscribe", { ...(isSpace(item!) ? { space: item } : { item }), ...(values.off ? { on: false } : {}) })
    case "pr-sync": {
      needs(words, 1, 1, usage)
      const interval = count(text(values, "interval"), "interval")
      if (interval !== undefined && interval < 60) throw new RelayUsage("--interval takes seconds, 60 or more")
      if (interval !== undefined && values.once) throw usage()
      return { method: "obj_pr_sync", params: { space: item, ...(values.once ? { once: true } : { interval: interval ?? 300 }) } }
    }
    case "wake":
      needs(words, 1, 2, usage)
      return mutate("obj_wake", { item, ...(second !== undefined ? { note: second } : {}), ...(values.fresh ? { fresh: true } : {}) })
    case "import-ledger": {
      needs(words, 1, 1, usage)
      const repos: Record<string, string> = {}
      const given = values.repo
      for (const pair of Array.isArray(given) ? given : given === undefined ? [] : [String(given)]) {
        const match = /^([a-z0-9][a-z0-9-]*)=([A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+)$/.exec(pair)
        if (!match) throw new RelayUsage("--repo takes <name>=<owner>/<repo>, like platform=acme/platform")
        repos[match[1]!] = match[2]!
      }
      const roster = text(values, "roster")
      return {
        method: "obj_import",
        params: {
          ledger: item,
          ...(roster !== undefined ? { roster } : {}),
          space: text(values, "space") ?? "local/platform",
          roster_space: text(values, "roster-space") ?? "local/scp",
          repos,
          apply: values.apply === true,
        },
      }
    }
    case "inbox": {
      needs(words, 0, 0, usage)
      const read = text(values, "read")
      if (read !== undefined || values["read-all"]) {
        if (read !== undefined && values["read-all"]) throw usage()
        return mutate("obj_inbox_mark", { ...(read !== undefined ? { ids: read.split(",").filter(Boolean) } : { all: true }), read: true })
      }
      return { method: "obj_inbox", params: { ...(values.unread ? { unread: true } : {}), ...page(values) } }
    }
  }
  throw usage()
}

/** `--pr-source gh` lets `obj pr-sync` read the space's pull requests with the user's gh; `none` stops it */
function prSourceOf(value: string): string | null {
  if (value !== "gh" && value !== "none") throw new RelayUsage("--pr-source takes gh or none")
  return value === "gh" ? "gh" : null
}

/** a space is named by `local/<slug>`, `<org>/<slug>` or a bare slug: no short id, no deeper path */
function isSpace(word: string): boolean {
  return /^([^/]+\/)?[a-z0-9][a-z0-9-]{0,31}$/.test(word) && !/^[A-Z]/.test(word)
}

function linkCommand(words: string[], values: Values, usage: () => RelayUsage, mutate: Mutate): ObjCall {
  const [item] = words
  const relations = (["blocks", "blocked-by", "related", "duplicate"] as const).filter((type) => values[type] !== undefined)
  if (relations.length > 1) throw usage()
  const relation = relations[0]
  if (relation) {
    needs(words, 1, 1, usage)
    if (values.kind !== undefined || values.title !== undefined) throw usage()
    return mutate("obj_put", { type: "relation", item, relation: relation.replace("-", "_"), to: values[relation] })
  }
  needs(words, 2, 2, usage)
  const url = words[1]!
  if (!/^(https?:\/\/|scp:)\S+$/.test(url)) throw new RelayUsage("a link is an http(s) or scp: url")
  const kind = oneOf(values, "kind", LINK_KINDS) ?? linkKind(url)
  return mutate("obj_put", { type: "link", item, url, kind, ...defined({ title: text(values, "title") }) })
}

function initiativeCommand(action: string, words: string[], values: Values, usage: () => RelayUsage, mutate: Mutate): ObjCall {
  const [item, project] = words
  switch (action) {
    case "ls": {
      const space = text(values, "space")
      return {
        method: "obj_items",
        params: {
          ...(space ? { space } : {}),
          filter: ["kind:initiative", ...words].join(" "),
          ...page(values),
          ...(values.all ? { include_archived: true } : {}),
        },
      }
    }
    case "new": {
      needs(words, 1, 1, usage)
      const space = text(values, "space")
      if (!space) throw new RelayUsage(`${CLI_NAME} initiative new needs --space`)
      return mutate("obj_create", { space, ...itemFields(values, "initiative"), kind: "initiative", title: item })
    }
    case "show":
      needs(words, 1, 1, usage)
      return { method: "obj_get", params: { item, ...include(values) } }
    case "set": {
      needs(words, 1, 1, usage)
      const set = itemFields(values, "initiative")
      if (!Object.keys(set).length) throw new RelayUsage(`${CLI_NAME} initiative set needs a field flag`)
      return mutate("obj_update", { item, set, ...versioned(values) })
    }
    case "link":
      needs(words, 2, 2, usage)
      return { ...mutate("obj_update", { item: project, set: {} }), merge: { field: "initiatives", id: item!, remove: values.rm === true } }
  }
  throw usage()
}

function spaceCommand(action: string, words: string[], values: Values, usage: () => RelayUsage, mutate: Mutate): ObjCall {
  const [space, second] = words
  switch (action) {
    case "ls":
      needs(words, 0, 0, usage)
      return { method: "obj_spaces", params: values.all ? { include_archived: true } : {} }
    case "show":
      needs(words, 1, 1, usage)
      return { method: "obj_spaces", params: { space } }
    case "new": {
      needs(words, 2, 2, usage)
      if (!/^[a-z0-9][a-z0-9-]{0,31}$/.test(space!)) throw new RelayUsage("a space slug is lowercase letters, digits and -, at most 32")
      if (!/^[A-Z][A-Z0-9]{0,9}$/.test(second!)) throw new RelayUsage("a space key is an uppercase letter, then up to 9 uppercase letters or digits")
      return mutate("obj_space_create", {
        slug: space,
        key: second,
        ...defined({
          name: text(values, "name"),
          description: text(values, "body"),
          timezone: text(values, "timezone"),
          access: oneOf(values, "access", ACCESS),
        }),
        ...(values.org ? { org: true } : {}),
      })
    }
    case "set": {
      needs(words, 1, 1, usage)
      const set = defined({
        name: text(values, "name"),
        description: text(values, "body"),
        timezone: text(values, "timezone"),
        access: oneOf(values, "access", ACCESS),
        ...(values.archived ? { archived: true } : {}),
        ...(values["pr-source"] !== undefined ? { settings: { pr_source: prSourceOf(text(values, "pr-source")!) } } : {}),
      })
      if (!Object.keys(set).length) throw new RelayUsage(`${CLI_NAME} space set needs --name, --body, --access, --timezone, --archived or --pr-source`)
      return mutate("obj_space_update", { space, set })
    }
    case "member": {
      needs(words, 2, 2, usage)
      const role = oneOf(values, "role", ROLES)
      if (values.rm && (role || values.tree)) throw usage()
      return mutate("obj_space_member", {
        space,
        principal: second,
        ...(values.rm ? { remove: true } : { role: role ?? "member" }),
        ...(values.tree ? { tree: true } : {}),
      })
    }
  }
  throw usage()
}

function cycleCommand(action: string, words: string[], values: Values, usage: () => RelayUsage, mutate: Mutate): ObjCall {
  const [first, second, third] = words
  switch (action) {
    case "ls":
      needs(words, 1, 1, usage)
      return { method: "obj_records", params: { type: "cycle", space: first } }
    case "new":
      needs(words, 3, 3, usage)
      if (!DATE.test(second!) || !DATE.test(third!)) throw new RelayUsage("a cycle takes its first and last day as YYYY-MM-DD")
      return mutate("obj_put", { type: "cycle", space: first, starts_on: second, ends_on: third, ...defined({ name: text(values, "name") }) })
    case "add":
      needs(words, 2, 2, usage)
      return aliased(mutate("obj_update", { item: first, set: { cycle: second === "none" ? null : second } }), { cycle: second })
  }
  throw usage()
}

/** how many pages of a space's cycles a cycle alias reads at most */
const CYCLE_PAGES = 20

type Item = { id?: string; kind?: string; space?: string; initiatives?: string[]; version?: number }
type Cycle = { id: string; status?: string; starts_on?: string }

/** the obj_update params a call changes: its own, or a close batch's update */
function updateOf(call: ObjCall): Record<string, unknown> {
  if (call.method !== "obj_batch") return call.params
  const ops = call.params.ops as { method: string; params: Record<string, unknown> }[]
  return ops[ops.length - 1]!.params
}

/** fills in what an objectives call needs read first: an initiative link's list, a close's field, a cycle alias */
export async function resolveObjCall(call: ObjCall, obj: ObjectivesClient): Promise<void> {
  const update = updateOf(call)
  if (call.merge) {
    const project: Item = await obj.get(update.item as string)
    const initiative: Item = await obj.get(call.merge.id)
    const id = initiative.id ?? call.merge.id
    const list = (project.initiatives ?? []).filter((other) => other !== id)
    update.set = { [call.merge.field]: call.merge.remove ? list : [...list, id] }
    if (project.version != null) update.if_version = project.version
  }
  if (call.close) {
    const item: Item = await obj.get(update.item as string)
    if (typeof item.kind === "string" && item.kind !== "issue") update.set = { status: call.close === "canceled" ? "canceled" : "completed" }
  }
  if (call.cycle) {
    const fields = (call.method === "obj_create" ? call.params : update.set) as Record<string, unknown>
    const space =
      call.method === "obj_create" && typeof call.params.space === "string"
        ? call.params.space
        : (await obj.get((call.method === "obj_create" ? call.params.parent : update.item) as string)).space
    const records: Cycle[] = []
    let cursor: string | null | undefined
    for (let page = 0; page < CYCLE_PAGES; page++) {
      const answer = await obj.records("cycle", { space }, cursor ? { cursor } : {})
      records.push(...(answer.records as unknown as Cycle[]))
      cursor = answer.cursor
      if (!cursor || (call.cycle === "current" && records.some((cycle) => cycle.status === "current"))) break
    }
    const wanted =
      call.cycle === "current"
        ? records.find((cycle) => cycle.status === "current")
        : records.filter((cycle) => cycle.status === "upcoming").sort((a, b) => (a.starts_on ?? "").localeCompare(b.starts_on ?? ""))[0]
    if (!wanted) throw new RelayUsage(`${space} has no ${call.cycle} cycle`)
    fields.cycle = wanted.id
  }
}
