import { createHash } from "node:crypto"
import { linkKind, type ObjectivesClient } from "@scp-dev/core"

/** a status glyph of the ledger and what it maps to */
const GLYPHS: Record<string, { state: string; status: string; label?: string }> = {
  "💡": { state: "backlog", status: "backlog" },
  "🧭": { state: "triage", status: "backlog", label: "owner-direction" },
  "🛠": { state: "in_progress", status: "in_progress" },
  "✅": { state: "done", status: "completed" },
  "🐛": { state: "in_progress", status: "in_progress", label: "bug" },
  "🐞": { state: "in_progress", status: "in_progress", label: "bug" },
  "⏸": { state: "blocked", status: "paused" },
  "🅿": { state: "blocked", status: "paused" },
  "👤": { state: "blocked", status: "paused", label: "waiting-on-owner" },
}
const GLYPH_RUN = /^((?:\(done\)\s*)?)((?:(?:💡|🧭|🛠️?|✅|🐛|🐞|⏸️?|🅿️?|👤|📦|🚚|🗂️?|⚠️?|🔴|🔎|🔁|🧪|📊|⏳|ℹ️?|🛒|🧹|💲|❗|🔧)\s*(?:→\s*)?)+)/u
const DATED = /^(?:\d{4}-\d{2}-\d{2}|\d{2}-\d{2})\b/
const FULL_DATE = /\b(\d{4}-\d{2}-\d{2})\b/
const LANE = /\b[Ll]ane:?\s+`?([a-z0-9][a-z0-9]*(?:-[a-z0-9]+)+)`?/
const URL = /https?:\/\/[^\s)<>\]"'`]+[^\s)<>\]"'`.,;:]/g
const REPO_REF = /\b([a-z0-9][a-z0-9-]*) #(\d+)\b/g
const TITLE_CHARS = 120
const LINKS_MAX = 32

export type Progress = { state: string; status: string }
export type LedgerEntry = {
  line: number
  section: string
  topic: boolean
  glyph: string
  kind: "issue" | "project"
  state: string
  status: string
  labels: string[]
  title: string
  text: string
  date: string | null
  lane: string | null
  links: string[]
}
export type LedgerParse = { topics: { title: string; line: number }[]; entries: LedgerEntry[]; skipped: number }

function glyphsOf(done: string, run: string): string[] {
  const glyphs = [...run.matchAll(/💡|🧭|🛠|✅|🐛|🐞|⏸|🅿|👤/gu)].map((match) => match[0])
  return done ? [...glyphs, "✅"] : glyphs
}

/** the title an entry shows: its first bold run, else its first clause */
export function entryTitle(rest: string): string {
  const bold = /^(?:\([^)]{0,40}\)\s*)?\*\*(.+?)\*\*/.exec(rest)
  const raw = bold ? bold[1]! : (/^(.+?)(?:: | — | - |\. |$)/.exec(rest)?.[1] ?? rest)
  return cutTitle(raw)
}

/** a title on one line, at most TITLE_CHARS characters */
export function cutTitle(raw: string): string {
  const title = raw.replace(/\s+/g, " ").trim()
  const units = [...title]
  return units.length > TITLE_CHARS ? `${units.slice(0, TITLE_CHARS - 3).join("")}...` : title
}

/** the links an entry names: its URLs, and `<repo> #N` for a repo `repos` maps to owner/name */
export function entryLinks(text: string, repos: Record<string, string>): string[] {
  const links: string[] = []
  const add = (url: string) => {
    if (!links.includes(url) && links.length < LINKS_MAX) links.push(url)
  }
  for (const match of text.matchAll(URL)) add(match[0])
  for (const match of text.matchAll(REPO_REF)) {
    const repo = Object.hasOwn(repos, match[1]!) ? repos[match[1]!] : undefined
    if (repo) add(`https://github.com/${repo}/pull/${match[2]}`)
  }
  return links
}

/** the ledger's topics and feature entries; dated log lines and other glyphs are skipped */
export function parseLedger(text: string, repos: Record<string, string> = {}): LedgerParse {
  const lines = text.split("\n")
  const topics: { title: string; line: number }[] = []
  const entries: LedgerEntry[] = []
  let skipped = 0
  let section = ""
  let topic = false
  let sectionDate: string | null = null
  for (let at = 0; at < lines.length; at++) {
    const line = lines[at]!
    const heading = /^(#{2,6})\s+(.+?)\s*$/.exec(line)
    if (heading) {
      section = heading[2]!
      topic = !DATED.test(section)
      sectionDate = FULL_DATE.exec(section)?.[1] ?? (topic ? sectionDate : null)
      if (topic) topics.push({ title: section, line: at + 1 })
      continue
    }
    if (!line.startsWith("- ")) continue
    let end = at + 1
    while (end < lines.length && /^\s+\S/.test(lines[end]!)) end++
    const body = lines.slice(at, end).join("\n").slice(2)
    const first = line.slice(2)
    const run = GLYPH_RUN.exec(first)
    const glyphs = run ? glyphsOf(run[1]!, run[2]!) : []
    const rest = run ? first.slice(run[0].length) : first
    if (!glyphs.length || DATED.test(rest)) {
      skipped++
      at = end - 1
      continue
    }
    const glyph = glyphs[glyphs.length - 1]!
    const mapped = GLYPHS[glyph]!
    const date = FULL_DATE.exec(first)?.[1] ?? sectionDate
    const lane = LANE.exec(body)?.[1] ?? null
    const labels = [...new Set(glyphs.map((g) => GLYPHS[g]!.label).filter((label): label is string => label !== undefined))]
    const notStarted = /not started/i.test(body)
    const state = glyph === "💡" && (notStarted || date === null) ? "triage" : mapped.state
    entries.push({
      line: at + 1,
      section,
      topic,
      glyph,
      kind: lane ? "project" : "issue",
      state,
      status: mapped.status,
      labels,
      title: entryTitle(rest),
      text: body,
      date,
      lane,
      links: entryLinks(body, repos),
    })
    at = end - 1
  }
  return { topics, entries, skipped }
}

export type RosterRow = { line: number; lane: string; slice: string; branch: string; status: string; progress: Progress; health: string | null }
export type RosterParse = { title: string; rows: RosterRow[]; notes: string[] }

/** a roster row's status cell as a project status, and a health when it reads as stuck */
export function rosterProgress(status: string): { progress: Progress; health: string | null } {
  if (/\b(BROKEN|parked)\b/i.test(status)) return { progress: { state: "blocked", status: "paused" }, health: "off_track" }
  if (/^(MERGED|done|DONE)\b/.test(status) || /\bMERGED\b/.test(status)) return { progress: { state: "done", status: "completed" }, health: null }
  if (/\b(READY|in CI)\b/.test(status)) return { progress: { state: "in_review", status: "paused" }, health: null }
  return { progress: { state: "in_progress", status: "in_progress" }, health: null }
}

/** a roster's rows and the free text between them */
export function parseRoster(text: string): RosterParse {
  const lines = text.split("\n")
  const title = /^#\s+(.+)$/m.exec(text)?.[1]?.trim() ?? "Roster"
  const rows: RosterRow[] = []
  const notes: string[] = []
  lines.forEach((line, at) => {
    if (!line.startsWith("|")) {
      if (line.trim() && !line.startsWith("# ")) notes.push(line)
      return
    }
    const cells = line
      .slice(1, line.endsWith("|") ? -1 : undefined)
      .split("|")
      .map((cell) => cell.trim())
    if (cells.length < 4 || cells[0] === "lane" || /^-+$/.test(cells[0]!)) return
    const [lane, slice, branch, ...status] = cells as [string, string, string, ...string[]]
    const joined = status.join(" | ")
    rows.push({ line: at + 1, lane, slice, branch, status: joined, ...rosterProgress(joined) })
  })
  return { title, rows, notes }
}

export type PlannedItem = {
  space: string
  ext_key: string
  kind: "initiative" | "project" | "issue"
  title: string
  body: string
  progress: Progress
  labels: string[]
  created_at: string | null
  /** the ext_key of the item it goes under */
  parent: string | null
  /** the ext_keys of the initiatives a project links */
  initiatives: string[]
  links: string[]
  health: string | null
  source: string
  line: number
  /** the key an earlier import may have given the same row: a lane's key once spelled each UTF-16 unit outside the key's characters as `-` */
  legacy_key?: string
  /** with a legacy key, the lane the row stands for: an item under either key is the row's own only when its title names this lane */
  lane?: string
  /** the import's fingerprint of what it writes: title, body and progress */
  sha: string
  /** and of its links and health */
  links_sha: string
}
export type ImportPlan = { space: string; rosterSpace: string; items: PlannedItem[]; skipped: number }

function hex(text: string, n: number): string {
  return createHash("sha256").update(text).digest("hex").slice(0, n)
}

/** the fingerprint an import keeps in an item's body: what it wrote, so a later run tells its own text from a person's edit */
export function importSha(kind: string, title: string, text: string, progress: Progress): string {
  return hex(JSON.stringify([title, text, kind === "issue" ? progress.state : progress.status]), 12)
}

/** the fingerprint of what an import writes beside the item: its links and its health */
export function linksSha(links: string[], health: string | null): string {
  return hex(JSON.stringify([links, health]), 8)
}

const FOOTER = /\n\n<!-- scp-import (.+?) line ([0-9]+) sha ([0-9a-f]{12}) links ([0-9a-f]{8}) -->$/

/** an imported item's body: the source text, then the footer that names its source and fingerprints */
export function importBody(text: string, source: string, line: number, sha: string, links: string): string {
  return `${text}\n\n<!-- scp-import ${source} line ${line} sha ${sha} links ${links} -->`
}

/** an imported body split into its text and the fingerprints its footer holds */
export function splitImportBody(body: string): { text: string; sha: string | null; links: string | null } {
  const footer = FOOTER.exec(body)
  return footer ? { text: body.slice(0, footer.index), sha: footer[3]!, links: footer[4]! } : { text: body, sha: null, links: null }
}

function item(space: string, fields: Omit<PlannedItem, "space" | "body" | "sha" | "links_sha"> & { text: string }): PlannedItem {
  const sha = importSha(fields.kind, fields.title, fields.text, fields.progress)
  const links_sha = linksSha(fields.links, fields.health)
  const { text, ...rest } = fields
  return { space, ...rest, body: importBody(text, fields.source, fields.line, sha, links_sha), sha, links_sha }
}

/** keys unique per space: a repeat gets `.2`, `.3`... */
function keyer(): (base: string) => string {
  const seen = new Map<string, number>()
  return (base) => {
    const n = (seen.get(base) ?? 0) + 1
    seen.set(base, n)
    return n === 1 ? base : `${base}.${n}`
  }
}

/** what an import writes: an initiative and a project per topic, an issue or a sub-project per entry, the roster's lanes as projects */
export function planImport(
  ledger: { text: string; source: string } | undefined,
  roster: { text: string; source: string } | undefined,
  opts: { space: string; rosterSpace: string; repos: Record<string, string> },
): ImportPlan {
  const items: PlannedItem[] = []
  let skipped = 0
  if (ledger) {
    const parsed = parseLedger(ledger.text, opts.repos)
    skipped = parsed.skipped
    const key = keyer()
    const containers = new Map<string, { project: string; initiative: string | null }>()
    const container = (section: string, topic: boolean, line: number, open: boolean) => {
      const name = topic ? section : ""
      const known = containers.get(name)
      if (known) return known.project
      const id = hex(name, 16)
      const initiative = topic ? key(`ledger:init:${id}`) : null
      const project = key(`ledger:topic:${topic ? id : "dated"}`)
      if (initiative)
        items.push(
          item(opts.space, {
            ext_key: initiative,
            kind: "initiative",
            title: entryTitle(section),
            text: section,
            progress: { state: "in_progress", status: open ? "in_progress" : "completed" },
            labels: [],
            created_at: null,
            parent: null,
            initiatives: [],
            links: [],
            health: null,
            source: ledger.source,
            line,
          }),
        )
      items.push(
        item(opts.space, {
          ext_key: project,
          kind: "project",
          title: topic ? entryTitle(section) : "Ledger entries outside a topic",
          text: topic ? section : "Feature entries the ledger keeps outside its topic headings.",
          progress: { state: "in_progress", status: open ? "in_progress" : "completed" },
          labels: [],
          created_at: null,
          parent: null,
          initiatives: initiative ? [initiative] : [],
          links: [],
          health: null,
          source: ledger.source,
          line,
        }),
      )
      containers.set(name, { project, initiative })
      return project
    }
    const openTopics = new Set(parsed.entries.filter((e) => e.state !== "done").map((e) => (e.topic ? e.section : "")))
    for (const entry of parsed.entries) {
      const topicLine = entry.topic ? (parsed.topics.find((t) => t.title === entry.section)?.line ?? entry.line) : entry.line
      const parent = container(entry.section, entry.topic, topicLine, openTopics.has(entry.topic ? entry.section : ""))
      items.push(
        item(opts.space, {
          ext_key: key(`ledger:${hex(`${entry.kind}|${entry.section}|${entry.title.toLowerCase()}`, 16)}`),
          kind: entry.kind,
          title: entry.title,
          text: entry.text,
          progress: { state: entry.state, status: entry.status },
          labels: entry.labels,
          created_at: entry.date ? `${entry.date}T00:00:00Z` : null,
          parent,
          initiatives: [],
          links: entry.links,
          health: null,
          source: ledger.source,
          line: entry.line,
        }),
      )
    }
  }
  if (roster) {
    const parsed = parseRoster(roster.text)
    const key = keyer()
    const legacyKey = keyer()
    const initiative = key("roster:init")
    legacyKey("roster:init")
    const open = parsed.rows.some((row) => row.progress.status !== "completed")
    items.push(
      item(opts.rosterSpace, {
        ext_key: initiative,
        kind: "initiative",
        title: entryTitle(parsed.title),
        text: [parsed.title, ...parsed.notes].join("\n\n"),
        progress: { state: "in_progress", status: open ? "in_progress" : "completed" },
        labels: [],
        created_at: null,
        parent: null,
        initiatives: [],
        links: [],
        health: null,
        source: roster.source,
        line: 1,
      }),
    )
    for (const row of parsed.rows) {
      const prs = [...row.status.matchAll(/#(\d+)/g)].map((match) => match[1]!)
      const repo = Object.hasOwn(opts.repos, "scp") ? opts.repos.scp : undefined
      const links = [
        ...(repo ? [...new Set(prs)].map((n) => `https://github.com/${repo}/pull/${n}`) : []),
        ...(/^[A-Za-z0-9._/-]+$/.test(row.branch) && row.branch.includes("/") ? [`scp:branch/${row.branch}`] : []),
      ]
      const ext_key = key(`roster:${row.lane.replace(/[^A-Za-z0-9._:/#-]/gu, "-")}`)
      const legacy = legacyKey(`roster:${row.lane.replace(/[^A-Za-z0-9._:/#-]/g, "-")}`)
      items.push(
        item(opts.rosterSpace, {
          ext_key,
          ...(legacy !== ext_key ? { legacy_key: legacy, lane: row.lane } : {}),
          kind: "project",
          title: cutTitle(`${row.lane}: ${row.slice}`),
          text: `- slice: ${row.slice}\n- branch: ${row.branch}\n- status: ${row.status}`,
          progress: row.progress,
          labels: [],
          created_at: null,
          parent: null,
          initiatives: [initiative],
          links,
          health: row.health,
          source: roster.source,
          line: row.line,
        }),
      )
    }
  }
  return { space: opts.space, rosterSpace: opts.rosterSpace, items, skipped }
}

/** the plan as the dry run prints it: one row per item, then totals */
export function planLines(plan: ImportPlan): string[] {
  const kinds = { initiative: 0, project: 0, issue: 0 }
  const rows = plan.items.map((row) => {
    kinds[row.kind]++
    const progress = row.kind === "issue" ? row.progress.state : row.progress.status
    const labels = row.labels.length ? ` [${row.labels.join(",")}]` : ""
    return `${String(row.line).padStart(5)}  ${row.kind.padEnd(10)}  ${progress.padEnd(11)}  ${row.ext_key}  ${row.title}${labels}${row.links.length ? `  (${row.links.length} links)` : ""}`
  })
  return [
    ...rows,
    `${plan.items.length} items: ${kinds.initiative} initiatives, ${kinds.project} projects, ${kinds.issue} issues; ${plan.skipped} log lines skipped`,
  ]
}

type Existing = {
  id: string
  kind: string
  title: string
  body?: string
  state?: string
  status?: string
  version?: number
  ext_key?: string
  health?: string | null
}
export type ImportReport = {
  created: string[]
  updated: string[]
  unchanged: string[]
  conflicts: { ext_key: string; item: string }[]
  failed: { ext_key: string; error: string }[]
}

const LOOKUP_KEYS = 50

function errorText(error: unknown): string {
  if (error instanceof Error && "code" in error) return `${(error as Error & { code: string }).code}: ${error.message}`
  return error instanceof Error ? error.message : String(error)
}

/** the space an import writes to, created when it is missing: its slug is the address's last part, its key that in capitals */
async function ensureSpace(obj: ObjectivesClient, space: string): Promise<{ labels: string[] }> {
  try {
    const { spaces } = await obj.spaces({ space })
    return { labels: (spaces[0]?.labels ?? []).map((label) => label.name.toLowerCase()) }
  } catch (error) {
    if (!(error && typeof error === "object" && (error as { code?: string }).code === "not_found")) throw error
  }
  const slug = space.slice(space.lastIndexOf("/") + 1)
  const org = !/^(local|me)\//.test(space) && space.includes("/")
  await obj.spaceCreate({
    slug,
    key:
      slug
        .toUpperCase()
        .replace(/[^A-Z0-9]/g, "")
        .replace(/^[0-9]+/, "")
        .slice(0, 10) || "IMPORT",
    ...(org ? { org: true } : {}),
  })
  return { labels: [] }
}

/** the items of `space` that carry one of `keys`, by ext_key */
async function lookup(obj: ObjectivesClient, space: string, keys: string[], pageMax?: number): Promise<Map<string, Existing>> {
  const found = new Map<string, Existing>()
  for (let at = 0; at < keys.length; at += LOOKUP_KEYS) {
    const chunk = keys.slice(at, at + LOOKUP_KEYS)
    let cursor: string | null = null
    do {
      const page = await obj.items({
        space,
        filter: { field: "ext_key", op: "in", value: chunk },
        fields: ["body"],
        include_archived: true,
        ...(pageMax ? { limit: pageMax } : {}),
        ...(cursor ? { cursor } : {}),
      })
      for (const row of page.items as unknown as Existing[]) if (row.ext_key) found.set(row.ext_key, row)
      cursor = page.cursor ?? null
    } while (cursor)
  }
  return found
}

/** what an import writes beside an item: the links it does not have yet (`present`), and a status update with its health */
function besides(row: PlannedItem, item: string, present: ReadonlySet<string> = new Set()): { method: string; params: Record<string, unknown> }[] {
  return [
    ...row.links
      .filter((url) => !present.has(url))
      .map((url) => ({ method: "obj_put", params: { type: "link", item, url, kind: linkKind(url), meta: { imported: row.source } } })),
    ...(row.health ? [{ method: "obj_put", params: { type: "update", item, health: row.health, body: `imported from ${row.source}` } }] : []),
  ]
}

/** what an import cannot tell apart: entries that share a key (the first and its `.2`, `.3`... repeats) once one of them would change */
export const AMBIGUOUS = "entries that share this key changed, moved or were added before it, so which item is which is unclear; left for a person"

/** what an import cannot tell apart: a lane whose current and earlier keys hold two items, both or neither of which name the lane */
export const TWO_KEYS =
  "this lane's key and its earlier key hold two items, and both or neither name the lane, so which is its item is unclear; left for a person"

/** whether an item's title names a lane, as an import titles it: `<lane>: <slice>`, cut to the title's length */
function namesLane(title: string, lane: string): boolean {
  const named = `${lane.replace(/\s+/g, " ").trim()}:`
  return title.startsWith(named) || (title.endsWith("...") && named.startsWith(title.slice(0, -3)))
}

/**
 * the space and key of every planned row in a repeated group whose items cannot be matched to its entries: a repeat's key follows the
 * order of its entries, so when any member's imported text differs from the entry planned under its key, the entries may have moved.
 * A lone row counts as a group when an item of its `.2` repeat exists (`repeated`): an entry before it may have gone.
 */
function ambiguousRepeats(plan: ImportPlan, existing: Map<string, Existing>, repeated: ReadonlySet<string>): Set<string> {
  const planned = new Set(plan.items.map((row) => `${row.space} ${row.ext_key}`))
  const groups = new Map<string, PlannedItem[]>()
  for (const row of plan.items) {
    const base = /^(.+)\.([2-9]|[1-9][0-9]+)$/.exec(row.ext_key)?.[1]
    const group = `${row.space} ${base !== undefined && planned.has(`${row.space} ${base}`) ? base : row.ext_key}`
    groups.set(group, [...(groups.get(group) ?? []), row])
  }
  const out = new Set<string>()
  for (const rows of groups.values()) {
    if (rows.length < 2 && !repeated.has(`${rows[0]!.space} ${rows[0]!.ext_key}`)) continue
    const moved = rows.some((row) => {
      const had = existing.get(`${row.space} ${row.ext_key}`)
      return had !== undefined && splitImportBody(had.body ?? "").sha !== row.sha
    })
    if (moved) for (const row of rows) out.add(`${row.space} ${row.ext_key}`)
  }
  return out
}

/**
 * writes a plan: creates what is missing, updates what only this import changed, leaves a person's edits and reports them as conflicts,
 * and leaves repeated entries it cannot match to their items as conflicts too
 */
export async function applyImport(plan: ImportPlan, obj: ObjectivesClient, clientId: () => string, pageMax?: number): Promise<ImportReport> {
  const report: ImportReport = { created: [], updated: [], unchanged: [], conflicts: [], failed: [] }
  const ids = new Map<string, string>()
  const existing = new Map<string, Existing>()
  const repeated = new Set<string>()
  const undecided = new Set<string>()
  const planned = new Set(plan.items.map((row) => `${row.space} ${row.ext_key}`))
  for (const space of [...new Set(plan.items.map((row) => row.space))]) {
    const { labels } = await ensureSpace(obj, space)
    const wanted = [...new Set(plan.items.filter((row) => row.space === space).flatMap((row) => row.labels))]
    for (const name of wanted.filter((name) => !labels.includes(name.toLowerCase()))) await obj.put("label", { space, name, client_id: clientId() })
    const rows = plan.items.filter((row) => row.space === space)
    const lone = rows.filter((row) => !planned.has(`${space} ${row.ext_key}.2`))
    const siblings = (row: PlannedItem) => [`${row.ext_key}.2`, ...(row.legacy_key ? [`${row.legacy_key}.2`] : [])]
    const keys = [...rows.map((row) => row.ext_key), ...rows.flatMap((row) => (row.legacy_key ? [row.legacy_key] : [])), ...lone.flatMap(siblings)]
    const found = await lookup(obj, space, keys, pageMax)
    for (const row of rows) {
      const current = found.get(row.ext_key)
      const earlier = row.legacy_key ? found.get(row.legacy_key) : undefined
      let had = current ?? earlier
      if (current && earlier && current.id !== earlier.id) {
        const named = [current, earlier].filter((candidate) => namesLane(candidate.title, row.lane ?? ""))
        had = named.length === 1 ? named[0] : undefined
        if (!had) undecided.add(`${space} ${row.ext_key}`)
      }
      if (had) existing.set(`${space} ${row.ext_key}`, had)
    }
    for (const row of lone) if (siblings(row).some((key) => found.has(key))) repeated.add(`${space} ${row.ext_key}`)
  }
  const ambiguous = ambiguousRepeats(plan, existing, repeated)
  for (const row of plan.items) {
    const progress = row.kind === "issue" ? { state: row.progress.state } : { status: row.progress.status }
    const had = existing.get(`${row.space} ${row.ext_key}`)
    try {
      if (undecided.has(`${row.space} ${row.ext_key}`)) {
        report.failed.push({ ext_key: row.ext_key, error: TWO_KEYS })
        continue
      }
      if (ambiguous.has(`${row.space} ${row.ext_key}`)) {
        if (had) {
          ids.set(row.ext_key, had.id)
          report.conflicts.push({ ext_key: row.ext_key, item: had.id })
        } else report.failed.push({ ext_key: row.ext_key, error: AMBIGUOUS })
        continue
      }
      if (had) {
        ids.set(row.ext_key, had.id)
        const { text, sha, links } = splitImportBody(had.body ?? "")
        if (sha === row.sha && links === row.links_sha) {
          report.unchanged.push(row.ext_key)
          continue
        }
        const now = importSha(had.kind, had.title, text, { state: had.state ?? "", status: had.status ?? "" })
        if (sha === null || now !== sha) {
          report.conflicts.push({ ext_key: row.ext_key, item: had.id })
          continue
        }
        const set =
          sha === row.sha
            ? { body: `${text}${row.body.slice(row.body.lastIndexOf("\n\n<!-- scp-import "))}` }
            : { title: row.title, body: row.body, ...progress, ...(row.labels.length ? { labels: row.labels } : {}) }
        const stale: { method: string; params: Record<string, unknown> }[] = []
        const present = new Set<string>()
        if (row.links.length || links !== row.links_sha) {
          let cursor: string | null = null
          do {
            const page = await obj.records("link", { item: had.id }, { ...(pageMax ? { limit: pageMax } : {}), ...(cursor ? { cursor } : {}) })
            for (const link of page.records as { id: string; url: string; meta?: { imported?: string } }[]) {
              present.add(link.url)
              if (links !== row.links_sha && link.meta?.imported === row.source && !row.links.includes(link.url))
                stale.push({ method: "obj_rm", params: { type: "link", id: link.id } })
            }
            cursor = page.cursor ?? null
          } while (cursor)
        }
        if (links !== row.links_sha) {
          if (row.health === null && had.health)
            stale.push({ method: "obj_put", params: { type: "update", item: had.id, health: "on_track", body: `imported from ${row.source}` } })
        }
        await obj.batch(
          [
            { method: "obj_update", params: { item: had.id, set, ...(had.version !== undefined ? { if_version: had.version } : {}) } },
            ...stale,
            ...besides(row, had.id, present),
          ],
          clientId(),
        )
        report.updated.push(row.ext_key)
        continue
      }
      const parent = row.parent === null ? undefined : ids.get(row.parent)
      if (row.parent !== null && parent === undefined) throw new Error(`its parent ${row.parent} was not written`)
      const initiatives = row.initiatives.map((key) => ids.get(key)).filter((id): id is string => id !== undefined)
      const ops = [
        {
          method: "obj_create",
          params: {
            ...(parent === undefined ? { space: row.space } : { parent }),
            kind: row.kind,
            title: row.title,
            body: row.body,
            ext_key: row.ext_key,
            ...progress,
            ...(row.labels.length ? { labels: row.labels } : {}),
            ...(initiatives.length ? { initiatives } : {}),
            ...(row.created_at ? { created_at: row.created_at } : {}),
          },
        },
        ...besides(row, "$0"),
      ]
      const { results } = await obj.batch(ops, clientId())
      const id = (results[0] as { id?: string } | undefined)?.id
      if (id) ids.set(row.ext_key, id)
      report.created.push(row.ext_key)
    } catch (error) {
      report.failed.push({ ext_key: row.ext_key, error: errorText(error) })
    }
  }
  return report
}

/** what an applied import did, as lines */
export function reportLines(report: ImportReport): string[] {
  return [
    ...report.conflicts.map((row) => `conflict ${row.ext_key}: ${row.item} changed since it was imported; left as it is`),
    ...report.failed.map((row) => `failed ${row.ext_key}: ${row.error}`),
    `${report.created.length} created, ${report.updated.length} updated, ${report.unchanged.length} unchanged, ${report.conflicts.length} conflicts, ${report.failed.length} failed`,
  ]
}
