import { bool, oneOf, str, ToolInputError, whole } from "./mcp-tools"

type Json = Record<string, unknown>

const OBJ_ACTIONS = ["list", "show", "create", "update", "claim", "comment", "link", "wake"] as const
const OBJ_ARGS: Record<(typeof OBJ_ACTIONS)[number], string[]> = {
  list: ["query", "view", "space", "limit", "cursor"],
  show: ["item", "include"],
  create: ["kind", "title", "body", "space", "parent", "fields"],
  update: ["item", "set", "if_version"],
  claim: ["item", "release"],
  comment: ["item", "text"],
  link: ["item", "url", "link_kind", "title", "relation", "to"],
  wake: ["item", "note", "fresh"],
}
const INCLUDE = ["children", "comments", "relations", "links", "updates", "events"]
const LINK_KINDS = ["pr", "commit", "release", "artifact", "doc", "attachment", "other"] as const
const RELATIONS = ["blocks", "blocked_by", "related", "duplicate"] as const
const CREATE_OWN = ["kind", "title", "body", "space", "parent"]

function object(args: Json, key: string): Json | undefined {
  const value = args[key]
  if (value === undefined) return undefined
  if (typeof value !== "object" || value === null || Array.isArray(value)) throw new ToolInputError(`${key} must be an object of item fields`)
  return value as Json
}

/** the obj_* request a relay_objectives call sends */
export function objToolCall(args: Json, clientId: () => string): { method: string; params: Json } {
  const action = args.action === undefined ? "list" : oneOf(args, "action", OBJ_ACTIONS)
  for (const key of Object.keys(args).sort())
    if (key !== "action" && !OBJ_ARGS[action].includes(key)) throw new ToolInputError(`${key} does not go with action ${action}`)
  const item = () => str(args, "item", true)
  const mutate = (method: string, params: Json) => ({ method, params: { ...params, client_id: clientId() } })
  switch (action) {
    case "list": {
      const query = str(args, "query")
      const view = str(args, "view")
      const space = str(args, "space")
      const limit = whole(args, "limit")
      const cursor = str(args, "cursor")
      return {
        method: "obj_items",
        params: {
          ...(space !== undefined ? { space } : {}),
          ...(view !== undefined ? { view } : {}),
          ...(query?.trim() ? { filter: query } : {}),
          ...(limit !== undefined ? { limit } : {}),
          ...(cursor !== undefined ? { cursor } : {}),
        },
      }
    }
    case "show": {
      const include = args.include
      if (include !== undefined && (!Array.isArray(include) || include.some((part) => typeof part !== "string" || !INCLUDE.includes(part))))
        throw new ToolInputError(`include must be a list of ${INCLUDE.join(", ")}`)
      return { method: "obj_get", params: { item: item(), ...(include?.length ? { include } : {}) } }
    }
    case "create": {
      const kind = args.kind === undefined ? "issue" : oneOf(args, "kind", ["issue", "project", "initiative"] as const)
      const space = str(args, "space")
      const parent = str(args, "parent")
      if ((space === undefined) === (parent === undefined)) throw new ToolInputError("create takes space or parent, one of them")
      if (kind === "initiative" && parent !== undefined) throw new ToolInputError("an initiative has no parent")
      const fields = object(args, "fields") ?? {}
      const clash = Object.keys(fields).find((key) => CREATE_OWN.includes(key))
      if (clash) throw new ToolInputError(`${clash} is an argument of its own, not one of fields`)
      const body = str(args, "body")
      return mutate("obj_create", {
        ...fields,
        ...(space !== undefined ? { space } : { parent }),
        kind,
        title: str(args, "title", true),
        ...(body !== undefined ? { body } : {}),
      })
    }
    case "update": {
      const set = object(args, "set")
      if (!set || !Object.keys(set).length) throw new ToolInputError("set must name at least one field, like state, priority or agent")
      const version = whole(args, "if_version")
      return mutate("obj_update", { item: item(), set, ...(version !== undefined ? { if_version: version } : {}) })
    }
    case "claim":
      return mutate("obj_claim", { item: item(), ...(bool(args, "release") ? { release: true } : {}) })
    case "comment":
      return mutate("obj_put", { type: "comment", item: item(), body: str(args, "text", true) })
    case "wake": {
      const target = item()
      const note = str(args, "note")
      return mutate("obj_wake", { item: target, ...(note !== undefined ? { note } : {}), ...(bool(args, "fresh") ? { fresh: true } : {}) })
    }
    case "link": {
      const url = str(args, "url")
      const relation = args.relation === undefined ? undefined : oneOf(args, "relation", RELATIONS)
      if ((url === undefined) === (relation === undefined)) throw new ToolInputError("link takes url, or relation and to")
      if (relation !== undefined) {
        if (args.link_kind !== undefined || args.title !== undefined) throw new ToolInputError("link_kind and title go with url")
        return mutate("obj_put", { type: "relation", item: item(), relation, to: str(args, "to", true) })
      }
      if (args.to !== undefined) throw new ToolInputError("to goes with relation")
      if (!/^(https?:\/\/|scp:)\S+$/.test(url!)) throw new ToolInputError("url must be an http(s) or scp: url")
      const kind = args.link_kind === undefined ? linkKind(url!) : oneOf(args, "link_kind", LINK_KINDS)
      const title = str(args, "title")
      return mutate("obj_put", { type: "link", item: item(), url, kind, ...(title !== undefined ? { title } : {}) })
    }
  }
}

/** a link's kind from its url, when the caller names none */
export function linkKind(url: string): string {
  if (/^https:\/\/github\.com\/[^/]+\/[^/]+\/pull\/\d+/.test(url)) return "pr"
  if (/^https:\/\/github\.com\/[^/]+\/[^/]+\/commit\/[0-9a-f]{7,40}/.test(url)) return "commit"
  if (/^https:\/\/github\.com\/[^/]+\/[^/]+\/releases\/tag\//.test(url)) return "release"
  return "other"
}

type Principals = Record<string, { name?: string; address?: string | null }>
type ItemRow = {
  short_id?: string
  kind?: string
  title?: string
  state?: string
  status?: string
  priority?: number
  agent?: string | null
  owner?: string | null
  address?: string
}

const PRIORITY_NAMES = ["-", "urgent", "high", "medium", "low"]

function who(id: string | null | undefined, principals: Principals | undefined): string {
  if (!id) return "-"
  const principal = principals?.[id]
  return principal?.address ?? principal?.name ?? id
}

function itemLine(row: ItemRow, principals?: Principals): string {
  const progress = row.kind === "issue" ? row.state : row.status
  return [row.short_id ?? "?", progress ?? "-", PRIORITY_NAMES[row.priority ?? 0] ?? "-", row.title ?? "", `@${who(row.agent, principals)}`].join("  ")
}

type ObjEvent = { space?: string; seq?: number; event?: { type?: string; item?: string | null; summary?: string; at?: string }; item?: ItemRow }

/** one live objectives event as a terminal line */
export function objEventLine(params: unknown): string {
  const value = (params ?? {}) as ObjEvent
  const event = value.event ?? {}
  return [event.at ?? "", value.item?.short_id ?? value.space ?? "", event.type ?? "", event.summary ?? ""].filter(Boolean).join("  ")
}

type Row = Record<string, unknown>

/** an included list of obj_get: the list itself, or the first page `{<name>|items|records, cursor}` */
function included(value: Row, key: string): Row[] | undefined {
  const list = value[key]
  if (Array.isArray(list)) return list as Row[]
  if (typeof list !== "object" || list === null) return undefined
  const page = list as Row
  const rows = [page[key], page.items, page.records].find(Array.isArray)
  return rows as Row[] | undefined
}

function firstLine(text: unknown): string {
  return typeof text === "string" ? (text.split("\n")[0] ?? "") : ""
}

/** the lists obj_get included, each under its name */
function includedLines(value: Row, principals: Principals | undefined): string[] {
  const lines: string[] = []
  const section = (key: string, line: (row: Row) => string) => {
    const rows = included(value, key)
    if (rows === undefined) return
    const page = value[key] as Row
    const more = !Array.isArray(page) && Boolean(page.cursor)
    lines.push("", `${key}:`, ...(rows.length ? rows.map((row) => `  ${line(row)}`) : ["  none"]), ...(more ? ["  more not shown"] : []))
  }
  section("children", (row) => itemLine(row as ItemRow, principals))
  section("comments", (row) => `${row.id ?? ""}  ${who(row.author as string | null, principals)}  ${row.created_at ?? ""}  ${firstLine(row.body)}`)
  section("links", (row) => [row.id, row.kind, row.url, row.title].filter(Boolean).join("  "))
  section("relations", (row) => {
    const other = row.to === value.id ? (row.from_short_id ?? row.from) : (row.to_short_id ?? row.to)
    return `${row.id ?? ""}  ${row.relation ?? ""}  ${other ?? ""}`
  })
  section("updates", (row) => `${row.id ?? ""}  ${row.health ?? ""}  ${row.created_at ?? ""}  ${firstLine(row.body)}`)
  section("events", (row) => [row.at, row.type, row.summary].filter(Boolean).join("  "))
  return lines
}

/** an objectives call's answer as terminal lines */
export function objLines(method: string, result: unknown): string[] {
  const value = (result ?? {}) as Record<string, unknown>
  const principals = value.principals as Principals | undefined
  switch (method) {
    case "obj_items": {
      const items = (value.items as ItemRow[] | undefined) ?? []
      const lines = items.length ? items.map((row) => itemLine(row, principals)) : ["no items"]
      if (value.cursor) lines.push(`more: --cursor ${value.cursor}`)
      return lines
    }
    case "obj_create":
    case "obj_update":
    case "obj_claim":
    case "obj_get": {
      const row = value as ItemRow & { body?: string; owner?: string | null }
      const lines = [itemLine(row, principals)]
      if (method === "obj_get") {
        if (row.address) lines.push(row.address)
        lines.push(`owner ${who(row.owner, principals)}`)
        if (row.body) lines.push("", row.body)
        lines.push(...includedLines(value, principals))
      }
      return lines
    }
    case "obj_spaces": {
      const spaces = (value.spaces as { address?: string; key?: string; name?: string; counts?: { open?: number } }[] | undefined) ?? []
      return spaces.length
        ? spaces.map((space) => `${space.key ?? "?"}  ${space.address ?? "?"}  ${space.name ?? ""}  ${space.counts?.open ?? 0} open`)
        : ["no spaces"]
    }
    case "obj_space_create":
    case "obj_space_update":
    case "obj_space_member": {
      const space = value as { key?: string; address?: string }
      return [`${space.key ?? "?"}  ${space.address ?? "?"}`]
    }
    case "obj_release":
      return [`${value.moved ?? 0} item(s) handed back`]
    case "obj_inbox": {
      const rows =
        (value.notifications as { id: string; item?: { short_id?: string }; reason?: string; summary?: string; read_at?: string | null }[] | undefined) ?? []
      const lines = rows.map((row) => `${row.read_at ? " " : "*"} ${row.item?.short_id ?? "?"}  ${row.reason ?? ""}  ${row.summary ?? ""}  (${row.id})`)
      return [`${value.unread ?? 0} unread`, ...lines]
    }
    case "obj_inbox_mark":
      return [`${value.updated ?? 0} marked`]
    case "obj_watch":
      return [`watching ${((value.watching as string[] | undefined) ?? []).join(", ") || "nothing"}`]
    case "obj_subscribe":
      return [value.subscribed ? "subscribed" : "unsubscribed"]
    case "obj_rm":
      return ["removed"]
    case "obj_records": {
      const records = (value.records as { id: string; name?: string | null; starts_on?: string; ends_on?: string; status?: string }[] | undefined) ?? []
      return records.length
        ? records.map((row) => [row.id, row.name ?? "", row.starts_on ?? "", row.ends_on ?? "", row.status ?? ""].filter(Boolean).join("  "))
        : ["none"]
    }
    case "obj_put": {
      const record = value as { id?: string }
      return [`saved ${record.id ?? ""}`.trim()]
    }
    case "obj_wake":
      return [`${value.outcome ?? "?"}${value.target ? ` ${who(value.target as string, principals)}` : ""}`]
    case "obj_batch":
      return [`${((value.results as unknown[] | undefined) ?? []).length} change(s) applied`]
  }
  return [JSON.stringify(result)]
}

const CONTEXT_FIELD_BYTES = 4096
const CONTEXT_ACTIVITY = 10
const CONTEXT_PRS = 16

/** `text` cut to at most `bytes` UTF-8 bytes at a character boundary, marked when cut */
function cutText(text: string, bytes: number): string {
  const encoded = new TextEncoder().encode(text)
  if (encoded.length <= bytes) return text
  let end = bytes
  while (end > 0 && (encoded[end]! & 0xc0) === 0x80) end--
  return `${new TextDecoder().decode(encoded.subarray(0, end))} [cut]`
}

type ContextRow = {
  item?: ItemRow & { body?: string }
  reason?: string | null
  question?: { text?: string; kind?: string; by?: string } | null
  last_update?: { kind?: string; text?: string; by?: string; at?: string | null; health?: string } | null
  prs?: { url?: string; meta?: { state?: string; checks?: string; review?: string } }[]
  activity?: { at?: string; type?: string; summary?: string; actor?: string }[]
  principals?: Principals
}

/** an item's decision context (obj_context) as plain text, for a side chat's seed or a woken lane's prompt */
export function objContextText(context: unknown): string {
  const value = (context ?? {}) as ContextRow
  const item = value.item ?? {}
  const principals = value.principals
  const progress = item.kind === "issue" ? item.state : item.status
  const lines = [
    `${item.short_id ?? "?"} ${item.title ?? ""} (${item.kind ?? "item"}, ${progress ?? "-"})${item.address ? ` ${item.address}` : ""}`,
    `owner ${who(item.owner, principals)}, agent ${who(item.agent, principals)}`,
  ]
  if (value.reason) lines.push(`needs a decision: ${value.reason}`)
  if (value.question?.text)
    lines.push(`open ${value.question.kind ?? "question"} from ${who(value.question.by, principals)}: ${cutText(value.question.text, CONTEXT_FIELD_BYTES)}`)
  if (value.last_update?.text)
    lines.push(
      `latest ${value.last_update.kind ?? "update"} from ${who(value.last_update.by, principals)}${value.last_update.at ? ` at ${value.last_update.at}` : ""}:`,
      cutText(value.last_update.text, CONTEXT_FIELD_BYTES),
    )
  for (const pr of (value.prs ?? []).slice(0, CONTEXT_PRS))
    lines.push(
      `pr ${pr.url ?? "?"}${pr.meta ? ` ${[pr.meta.state, pr.meta.checks && `checks ${pr.meta.checks}`, pr.meta.review && `review ${pr.meta.review}`].filter(Boolean).join(", ")}` : ""}`,
    )
  const activity = (value.activity ?? []).slice(0, CONTEXT_ACTIVITY)
  if (activity.length)
    lines.push("recent activity:", ...activity.map((e) => `  ${[e.at, e.type, who(e.actor, principals), e.summary].filter(Boolean).join("  ")}`))
  if (item.body?.trim()) lines.push("body:", cutText(item.body.trim(), CONTEXT_FIELD_BYTES))
  return lines.join("\n")
}
