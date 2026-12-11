import { linkKind, type ObjectivesClient, redactSecrets } from "@scp-dev/core"
import { RelayUsage, type Values } from "./common"

/** what a spawn grant asks the broker to map: an item for the worker, or nothing */
export type SpawnObjective = { item?: string; kind?: "issue" | "project"; brief?: string } | false

export const OBJ_TEXT_BYTES = 65536
const LINKS_MAX = 16
const OBJ_KINDS = ["issue", "project", "assign"]

/** `text` cut to at most `bytes` UTF-8 bytes, keeping its start or, with `tail`, its end */
export function cutBytes(text: string, bytes: number, tail = false): string {
  const encoded = new TextEncoder().encode(text)
  if (encoded.length <= bytes) return text
  let start = tail ? encoded.length - bytes : 0
  let end = tail ? encoded.length : bytes
  if (tail) while (start < encoded.length && (encoded[start]! & 0xc0) === 0x80) start++
  else while (end > 0 && (encoded[end]! & 0xc0) === 0x80) end--
  return new TextDecoder().decode(encoded.subarray(start, end))
}

/**
 * the objective a spawn's grant carries: undefined when objectives are off for this shell, false with --no-obj.
 * A worker becomes a child item (`kind`) under --obj or under the spawner's own item, its brief the prompt with credentials redacted;
 * --obj-kind assign makes it the agent of --obj itself.
 */
export function spawnObjective(
  values: Values,
  prompt: string | undefined,
  kind: "issue" | "project",
  env: Record<string, string | undefined>,
): SpawnObjective | undefined {
  const item = typeof values.obj === "string" ? values.obj : undefined
  const named = typeof values["obj-kind"] === "string" ? values["obj-kind"] : undefined
  if (values["no-obj"] === true) {
    if (item !== undefined || named !== undefined) throw new RelayUsage("--no-obj goes without --obj and --obj-kind")
    return false
  }
  if (named !== undefined && !OBJ_KINDS.includes(named)) throw new RelayUsage("--obj-kind takes issue, project or assign")
  if (named === "assign" && !item) throw new RelayUsage("--obj-kind assign needs --obj <item>")
  if (item === "") throw new RelayUsage("--obj takes an item: an obj_ id, a short id like SCP-142, or a path")
  if (env.SCP_OBJECTIVES_FLEET === "0") return undefined
  if (named === "assign") return { item: item! }
  const brief = prompt?.trim() ? cutBytes(redactSecrets(prompt), OBJ_TEXT_BYTES) : undefined
  return { ...(item !== undefined ? { item } : {}), kind: (named as "issue" | "project" | undefined) ?? kind, ...(brief !== undefined ? { brief } : {}) }
}

const GITHUB_LINK = /https:\/\/github\.com\/[A-Za-z0-9_.-]+\/[A-Za-z0-9_.-]+\/(?:pull\/\d+|commit\/[0-9a-f]{7,40}|releases\/tag\/[A-Za-z0-9_.+-]+)/g

/** the GitHub pull requests, commits and releases a hand-back names, each once, in order */
export function handbackLinks(output: string): string[] {
  const seen: string[] = []
  for (const match of output.matchAll(GITHUB_LINK)) {
    if (!seen.includes(match[0])) seen.push(match[0])
    if (seen.length === LINKS_MAX) break
  }
  return seen
}

function lastLine(output: string): string {
  const lines = output.split("\n").map((line) => line.trim())
  return lines.filter(Boolean).pop() ?? ""
}

/** whether a hand-back reads as blocked: a failed exit, or a last line that starts with "blocked" */
export function handbackBlocked(code: number, output: string): boolean {
  return code !== 0 || /^blocked\b/i.test(lastLine(output))
}

export type HandbackItem = { id: string; kind?: string; state_category?: string }
export type ObjOp = { method: string; params: Record<string, unknown> }

/**
 * what a worker's hand-back writes to its item: a comment with the output, the GitHub links it names that the item does not have yet
 * (`linked`), a state move (in_review, or blocked), then the item goes back to the spawn parent. A completed or canceled item keeps its state.
 */
export function handbackOps(
  item: HandbackItem,
  worker: { id: string; address: string },
  code: number,
  output: string,
  linked: ReadonlySet<string> = new Set(),
): ObjOp[] {
  const body = cutBytes(`${worker.address} handed back (exit ${code})${output.trim() ? `\n\n${output}` : ""}`, OBJ_TEXT_BYTES, true)
  const ops: ObjOp[] = [{ method: "obj_put", params: { type: "comment", kind: "handback", item: item.id, body } }]
  for (const url of handbackLinks(output))
    if (!linked.has(url)) ops.push({ method: "obj_put", params: { type: "link", item: item.id, url, kind: linkKind(url) } })
  const settled = item.state_category === "completed" || item.state_category === "canceled"
  const blocked = handbackBlocked(code, output)
  if (!settled && item.kind === "issue") ops.push({ method: "obj_update", params: { item: item.id, set: { state: blocked ? "blocked" : "in_review" } } })
  else if (!settled) {
    if (blocked) ops.push({ method: "obj_update", params: { item: item.id, set: { status: "paused" } } })
    const summary = cutBytes(lastLine(output) || `exit ${code}`, OBJ_TEXT_BYTES)
    ops.push({ method: "obj_put", params: { type: "update", item: item.id, health: blocked ? "at_risk" : "on_track", body: summary } })
  }
  ops.push({ method: "obj_release", params: { agent: worker.id, to: "parent" } })
  return ops
}

type Exited = { endpoint?: { id?: string; address?: string; objective?: { item?: string } | null } | null }

/**
 * a hand-back onto the worker's item, when the spawn mapped one: reads the item, then writes `handbackOps` in one batch. A held worker's later
 * run is no longer the item's agent once the first hand-back released it, so the spawn passes the item it handed back to before as `known`.
 */
export async function fleetHandback(
  obj: ObjectivesClient,
  exited: Exited,
  code: number,
  output: string,
  clientId: () => string,
  known?: string,
  pageMax?: number,
): Promise<string | undefined> {
  const endpoint = exited.endpoint
  const wanted = endpoint?.objective?.item ?? known
  if (!wanted || !endpoint?.id) return undefined
  const item: HandbackItem = await obj.get(wanted)
  const linked = new Set<string>()
  if (handbackLinks(output).length) {
    let cursor: string | null = null
    do {
      const page = await obj.records("link", { item: item.id }, { ...(pageMax ? { limit: pageMax } : {}), ...(cursor ? { cursor } : {}) })
      for (const link of page.records as { url?: unknown }[]) if (typeof link.url === "string") linked.add(link.url)
      cursor = page.cursor ?? null
    } while (cursor)
  }
  await obj.batch(handbackOps(item, { id: endpoint.id, address: endpoint.address ?? endpoint.id }, code, output, linked), clientId())
  return item.id
}
