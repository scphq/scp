import type { ObjCategory, ObjReviewPolicy, ObjRole, ObjState } from "./obj-types"
import type { ObjHost } from "./objectives"
import { RelayError } from "./protocol"
import { sha256Hex } from "./sha256"

export const NO_REVIEW: ObjReviewPolicy = { mode: "none" }

export type MaterialLink = { url: string; kind: string; meta: { sha?: unknown } }
type Holders = { owner: string | null; agent: string | null; last_agent: string | null; creator: string }
type Candidate = { id: string; controller: string; agent: boolean }

/** Unicode scalar order equals unsigned UTF-8 order, unlike UTF-16 code unit order. */
function urlOrder(a: MaterialLink, b: MaterialLink): number {
  let i = 0
  while (i < a.url.length && i < b.url.length) {
    const x = a.url.codePointAt(i)!
    const y = b.url.codePointAt(i)!
    if (x !== y) return x - y
    i += x > 0xffff ? 2 : 1
  }
  return a.url.length - b.url.length
}

export function reviewMaterial(item: { title: string; body: string; child_epoch: number }, links: MaterialLink[]): string {
  const heads = links
    .slice()
    .sort(urlOrder)
    .map(({ url, kind, meta }) => [url, kind === "pr" && typeof meta.sha === "string" && meta.sha ? meta.sha : null])
  return sha256Hex(JSON.stringify(["review-v1", item.title, item.body, heads, String(item.child_epoch)]))
}

export function addContributors(
  host: ObjHost,
  prior: string[],
  item: Holders,
  change: "create" | { before: Holders } | { requester: string } | "rebind",
): string[] {
  const ids = new Set(prior)
  const add = (p: string | null) => {
    const id = p && host.controller?.(p)
    if (id) ids.add(id)
  }
  if (typeof change === "object" && "before" in change) {
    for (const k of ["owner", "agent"] as const) {
      if (change.before[k] === item[k]) continue
      add(change.before[k])
      add(item[k])
    }
  } else {
    add(item.owner)
    add(item.agent)
    if (change !== "rebind") add(item.creator)
    if (typeof change === "object") {
      add(item.last_agent)
      add(change.requester)
    }
  }
  return [...ids]
}

export function homeReviewer(host: ObjHost, input: string): boolean {
  const slash = input.indexOf("/")
  return !input.startsWith("contact:") && (slash < 0 || host.isHome(input.slice(0, slash)))
}

export function reviewCandidate(host: ObjHost, policy: ObjReviewPolicy, id: string, role: (id: string) => ObjRole | null): Candidate | null {
  const p = host.principal(id)
  const controller = host.controller?.(id)
  if (policy.mode === "none" || !p || p.kind === "system" || !controller) return null
  const human = host.principal(controller)
  if (!human || (human.kind !== "human" && human.kind !== "member")) return null
  if (p.address && !homeReviewer(host, p.address)) return null
  const member = (id: string) => {
    const r = role(id)
    return r === "admin" || r === "member"
  }
  if (!member(id) || !member(controller)) return null
  const agent = p.kind === "agent"
  if (agent) {
    if (!p.address || policy.reviewer === "human" || !host.verifiedRoot?.(id) || host.ancestors(id).length || host.endpoint(id)?.retired) return null
  } else if (policy.reviewer === "orchestrator") return null
  return { id, controller, agent }
}

export function independentReviewer(host: ObjHost, candidate: Candidate, item: Pick<Holders, "agent" | "last_agent">, contributors: string[]): boolean {
  if (contributors.includes(candidate.controller)) return false
  if (!candidate.agent) return true
  const r = candidate.id
  const path = new Set([r, ...host.ancestors(r)])
  for (const a of [item.agent, item.last_agent]) {
    if (!a) continue
    if (path.has(a) || host.ancestors(a).some((id) => path.has(id)) || host.authority(r, a) || host.authority(a, r)) return false
  }
  return true
}

export function sendBackState(states: ObjState[]): string | null {
  const started = states.filter((s) => s.category === "started" && !s.needs_human)
  if (started.some((s) => s.id === "in_progress")) return "in_progress"
  return started.sort((a, b) => a.position - b.position || (a.id < b.id ? -1 : a.id > b.id ? 1 : 0))[0]?.id ?? null
}

export function requireApproval(
  policy: ObjReviewPolicy | undefined,
  before: { state_cat: ObjCategory; archived_at: number | null } | null,
  category: ObjCategory,
  patch: Record<string, unknown>,
  approval: () => string | null,
): string | null {
  if (policy?.mode !== "required" || category !== "completed" || before?.state_cat === "completed") return null
  if (before && Object.keys(patch).length !== 1) throw new RelayError("invalid_params", "complete with only state or status")
  const id = before && before.state_cat !== "canceled" && before.archived_at === null && approval()
  if (!id) throw new RelayError("scope_refused", "An independent review is required", undefined, { reason: "review_required" })
  return id
}

export function reviewPolicy(value: unknown): ObjReviewPolicy {
  if (!value || typeof value !== "object" || Array.isArray(value)) throw new RelayError("invalid_params", "review is a policy object")
  const p = value as Record<string, unknown>
  const keys = Object.keys(p)
  if (p.mode === "none" && keys.length === 1) return NO_REVIEW
  if (p.mode !== "required" || keys.some((k) => !["mode", "reviewer", "default_reviewer"].includes(k)))
    throw new RelayError("invalid_params", "review requires a mode and only its policy fields")
  const reviewer = p.reviewer
  if (reviewer !== "human" && reviewer !== "orchestrator" && reviewer !== "either")
    throw new RelayError("invalid_params", "reviewer is human, orchestrator or either")
  if (!("default_reviewer" in p)) return { mode: "required", reviewer }
  if (typeof p.default_reviewer !== "string" || !p.default_reviewer.trim() || p.default_reviewer.trim().startsWith("contact:"))
    throw new RelayError("invalid_params", "default_reviewer names one home principal")
  return { mode: "required", reviewer, default_reviewer: p.default_reviewer.trim() }
}
