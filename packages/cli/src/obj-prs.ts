import type { ObjectivesClient } from "@scp-dev/core"

/** a pull request as `gh pr view --json` reports the fields `obj pr-sync` reads */
export type GhPr = {
  number?: number
  state?: string
  isDraft?: boolean
  reviewDecision?: string | null
  statusCheckRollup?: { status?: string | null; conclusion?: string | null; state?: string | null }[] | null
  comments?: unknown[] | null
  reviews?: unknown[] | null
  headRefOid?: string
  updatedAt?: string
}

export type PrMeta = {
  number?: number
  state?: "open" | "draft" | "merged" | "closed"
  checks?: "pass" | "fail" | "pending"
  review?: "approved" | "changes_requested" | "pending"
  sha?: string
  updated_at?: string
  comments?: number
  reviews?: number
}

export type PrSignal = "review" | "comment" | "check_failed"

/** the `gh pr view` fields `obj pr-sync` asks for */
export const GH_PR_FIELDS = "number,state,isDraft,reviewDecision,statusCheckRollup,comments,reviews,headRefOid,updatedAt"

const FAILED = ["FAILURE", "ERROR", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"]
const PENDING = ["PENDING", "QUEUED", "IN_PROGRESS", "WAITING", "REQUESTED", "EXPECTED"]

/** a check's outcome: a check run's conclusion or status, a status context's state */
function outcome(check: { status?: string | null; conclusion?: string | null; state?: string | null }): "fail" | "pending" | "pass" {
  const word = (check.conclusion || check.state || (check.status === "COMPLETED" ? "SUCCESS" : check.status) || "PENDING").toUpperCase()
  if (FAILED.includes(word)) return "fail"
  if (PENDING.includes(word)) return "pending"
  return "pass"
}

/** a link's standard `pr` meta (CONTRACT C2.0) from what gh reports, with the comment and review counts the signals compare */
export function prMeta(pr: GhPr): PrMeta {
  const state = pr.state?.toUpperCase()
  const checks = pr.statusCheckRollup ?? []
  const outcomes = checks.map(outcome)
  const review = pr.reviewDecision?.toUpperCase()
  return {
    ...(typeof pr.number === "number" ? { number: pr.number } : {}),
    ...(state === "MERGED"
      ? { state: "merged" as const }
      : state === "CLOSED"
        ? { state: "closed" as const }
        : state === "OPEN"
          ? { state: pr.isDraft ? ("draft" as const) : ("open" as const) }
          : {}),
    ...(outcomes.length
      ? { checks: outcomes.includes("fail") ? ("fail" as const) : outcomes.includes("pending") ? ("pending" as const) : ("pass" as const) }
      : {}),
    ...(review === "APPROVED"
      ? { review: "approved" as const }
      : review === "CHANGES_REQUESTED"
        ? { review: "changes_requested" as const }
        : review === "REVIEW_REQUIRED"
          ? { review: "pending" as const }
          : {}),
    ...(pr.headRefOid ? { sha: pr.headRefOid } : {}),
    ...(pr.updatedAt ? { updated_at: pr.updatedAt } : {}),
    comments: (pr.comments ?? []).length,
    reviews: (pr.reviews ?? []).length,
  }
}

/** the PR event a new meta reports against the last one: a failed check first, then a review, then a comment; none the first time */
export function prSignal(old: PrMeta | undefined, now: PrMeta): PrSignal | undefined {
  if (!old || old.comments === undefined || old.reviews === undefined) return undefined
  if (now.checks === "fail" && (old.checks !== "fail" || old.sha !== now.sha)) return "check_failed"
  if ((now.reviews ?? 0) > old.reviews || (now.review !== undefined && now.review !== old.review)) return "review"
  if ((now.comments ?? 0) > old.comments) return "comment"
  return undefined
}

/** the meta fields `obj pr-sync` owns; a link's other meta, such as `imported`, is someone else's */
const PR_KEYS: (keyof PrMeta)[] = ["number", "state", "checks", "review", "sha", "updated_at", "comments", "reviews"]

/** whether two metas say the same, so an unchanged PR writes nothing */
export function sameMeta(a: PrMeta | undefined, b: PrMeta): boolean {
  if (!a) return false
  return PR_KEYS.every((key) => a[key] === b[key])
}

/** a link's meta with the fields sync owns replaced by `now`, the rest kept */
function mergedMeta(old: Record<string, unknown> | undefined, now: PrMeta): Record<string, unknown> {
  const kept = Object.fromEntries(Object.entries(old ?? {}).filter(([key]) => !(PR_KEYS as string[]).includes(key)))
  return { ...kept, ...now }
}

type Link = { id?: string; item?: string; url: string; kind?: string; meta?: PrMeta & Record<string, unknown> }
export type SyncReport = {
  checked: number
  written: number
  signals: { item: string; url: string; signal: PrSignal }[]
  failed: { url: string; error: string }[]
}

/** the space's `pr_source` setting, which must be `gh` before `obj pr-sync` reads any pull request */
export async function prSource(obj: ObjectivesClient, space: string): Promise<string | undefined> {
  const { spaces } = await obj.spaces({ space })
  const source = (spaces[0]?.settings as { pr_source?: unknown } | undefined)?.pr_source
  return typeof source === "string" ? source : undefined
}

/** every link of an item, page by page */
async function linksOf(obj: ObjectivesClient, item: string, pageMax?: number): Promise<Link[]> {
  const records: Link[] = []
  let after: string | null = null
  do {
    const listed = await obj.records("link", { item }, { ...(pageMax ? { limit: pageMax } : {}), ...(after ? { cursor: after } : {}) })
    records.push(...(listed.records as unknown as Link[]))
    after = listed.cursor ?? null
  } while (after)
  return records
}

/**
 * one pass over a space's PR links: reads each with `gh`, puts what changed by the link's id and its item's address (which routes the
 * read and the put to the item's home), with a signal for a new review, comment or failed check; the link's title and the meta fields sync does not own stay, read again after `gh` answers so a change made meanwhile is kept
 */
export async function prSync(
  obj: ObjectivesClient,
  space: string,
  gh: (url: string) => Promise<GhPr>,
  clientId: () => string,
  pageMax?: number,
): Promise<SyncReport> {
  const report: SyncReport = { checked: 0, written: 0, signals: [], failed: [] }
  let cursor: string | null = null
  do {
    const page = await obj.items({ space, ...(pageMax ? { limit: pageMax } : {}), ...(cursor ? { cursor } : {}) })
    for (const item of page.items) {
      if (!item.links_count) continue
      const ref = item.address || item.id
      const records = await linksOf(obj, ref, pageMax)
      for (const link of records.filter((record) => record.kind === "pr" && /^https:\/\/github\.com\//.test(record.url))) {
        report.checked++
        try {
          const meta = prMeta(await gh(link.url))
          if (sameMeta(link.meta, meta)) continue
          const latest = (await linksOf(obj, ref, pageMax)).find((record) => (link.id ? record.id === link.id : record.url === link.url))
          if (!latest || sameMeta(latest.meta, meta)) continue
          const signal = prSignal(latest.meta, meta)
          const target = link.id ? { id: link.id, item: ref } : { item: ref, url: link.url, kind: "pr" }
          await obj.put("link", { ...target, meta: mergedMeta(latest.meta, meta), ...(signal ? { signal } : {}), client_id: clientId() })
          report.written++
          if (signal) report.signals.push({ item: item.id, url: link.url, signal })
        } catch (error) {
          report.failed.push({ url: link.url, error: error instanceof Error ? error.message : String(error) })
        }
      }
    }
    cursor = page.cursor ?? null
  } while (cursor)
  return report
}
