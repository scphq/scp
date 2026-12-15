import type { ObjCategory, ObjEvent, ObjReview, ObjReviewPolicy, ObjRole, ObjSpaceSettings, ObjState } from "./obj-types"
import type { ObjHost } from "./objectives"
import { RelayError } from "./protocol"
import { sha256Hex } from "./sha256"

export const NO_REVIEW: ObjReviewPolicy = { mode: "none" }
export const UNKNOWN_CONTROLLER = "!unknown-controller"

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

function reviewHead({ kind, meta }: Pick<MaterialLink, "kind" | "meta">): string | null {
  return kind === "pr" && typeof meta.sha === "string" && meta.sha ? meta.sha : null
}

export function linkChangesMaterial(before: Pick<MaterialLink, "kind" | "meta"> | null, after: Pick<MaterialLink, "kind" | "meta">): boolean {
  return !before || reviewHead(before) !== reviewHead(after)
}

export function reviewMaterial(item: { title: string; body: string; child_epoch: number }, links: MaterialLink[]): string {
  const heads = links
    .slice()
    .sort(urlOrder)
    .map((link) => [link.url, reviewHead(link)])
  return sha256Hex(JSON.stringify(["review-v1", item.title, item.body, heads, String(item.child_epoch)]))
}

export function addContributors(
  host: ObjHost,
  prior: string[],
  item: Holders,
  change: "create" | { before: Holders } | { requesterController: string } | "rebind",
): string[] {
  const ids = new Set(prior)
  const lookup = host.contributionController ?? host.controller
  if (!lookup) return [...ids]
  const add = (p: string | null, incoming = false) => {
    if (p === null) return
    const id = lookup.call(host, p)
    if (id) ids.add(id)
    else if (incoming) ids.add(UNKNOWN_CONTROLLER)
  }
  if (typeof change === "object" && "before" in change) {
    for (const k of ["owner", "agent"] as const) {
      if (change.before[k] === item[k]) continue
      add(change.before[k])
      add(item[k], true)
    }
  } else {
    add(item.owner, change === "create")
    add(item.agent, change === "create")
    if (change !== "rebind") add(item.creator, change === "create")
    if (typeof change === "object") {
      add(item.last_agent)
      ids.add(change.requesterController)
    }
  }
  return [...ids]
}

export function homeReviewer(host: ObjHost, input: string): boolean {
  const slash = input.indexOf("/")
  return !input.startsWith("contact:") && (slash < 0 || host.isHome(input.slice(0, slash)))
}

export function orchestratorEligible(host: ObjHost, id: string): boolean {
  return !!host.verifiedRoot?.(id) && !host.ancestors(id).length && !host.endpoint(id)?.retired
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
    if (!p.address || policy.reviewer === "human" || !orchestratorEligible(host, id)) return null
  } else if (policy.reviewer === "orchestrator") return null
  return { id, controller, agent }
}

export function controllerExcluded(controller: string, contributors: string[]): boolean {
  return contributors.includes(UNKNOWN_CONTROLLER) || contributors.includes(controller)
}

export function independentReviewer(host: ObjHost, candidate: Candidate, item: Pick<Holders, "agent" | "last_agent">, contributors: string[]): boolean {
  if (controllerExcluded(candidate.controller, contributors)) return false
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

export function sendBackPatch(kind: string, states: ObjState[]) {
  if (kind !== "issue") return { status: "in_progress" }
  const state = sendBackState(states)
  return state ? { state } : null
}

export function dismissalCause(
  policyChanged: boolean,
  archived: boolean,
  category: ObjCategory,
  eligible: () => boolean,
  materialChanged: () => boolean,
): ObjReview["dismissal"] {
  if (policyChanged) return "policy_changed"
  if (archived) return "space_archived"
  if (category === "canceled") return "canceled"
  if (!eligible()) return "ineligible"
  return materialChanged() ? "material_changed" : null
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

export function checkReviewDefaults(settings: ObjSpaceSettings, states: ObjState[]): void {
  if (settings.review?.mode !== "required") return
  if (states.some((s) => s.category === "completed" && (s.id === settings.default_state || s.id === settings.triage_state)))
    throw new RelayError("invalid_params", "default and triage states cannot be completed under required review")
}

type Lifecycle = { state_cat: ObjCategory; archived_at: number | null }

export function protectCompleted(policy: ObjReviewPolicy | undefined, item: Lifecycle, material: boolean): void {
  if (policy?.mode === "required" && item.state_cat === "completed" && material)
    throw new RelayError("scope_refused", "Reopen before changing reviewed work", undefined, { reason: "reopen_first" })
}

export function checkReviewWrite(policy: ObjReviewPolicy | undefined, after: Lifecycle): void {
  if (policy?.mode !== "required") return
  if (after.archived_at !== null && after.state_cat !== "completed" && after.state_cat !== "canceled")
    throw new RelayError("scope_refused", "Close or cancel before archiving", undefined, { reason: "close_first" })
}

export function reviewChildAdded(before: Lifecycle & { parent: string | null }, after: Lifecycle & { parent: string | null }): boolean {
  const closed = (item: Lifecycle) => item.state_cat === "completed" || item.state_cat === "canceled"
  return after.parent !== before.parent || (before.archived_at !== null && after.archived_at === null) || (closed(before) && !closed(after))
}

export type RoundEvent = Pick<ObjReview, "id" | "state" | "used_version" | "dismissal" | "requested_by" | "reviewer">

export function reviewEvent(before: RoundEvent | null, after: RoundEvent) {
  const side = ({ id, state, used_version, dismissal }: RoundEvent) => ({ id, state, used_version, dismissal })
  const summaries = {
    requested: "Independent review requested",
    approved: "Independent review approved",
    changes_requested: "Independent review requested changes",
    dismissed: "Independent review dismissed",
  }
  const used = after.used_version !== null
  const assigned = after.state === "requested"
  const verdict = !used && (after.state === "approved" || after.state === "changes_requested")
  return {
    changes: { review: { from: before && side(before), to: side(after) } },
    summary: used ? "Independent review approval used" : summaries[after.state],
    reviewer: after.reviewer,
    requester: after.requested_by,
    assigned,
    status: assigned ? after.reviewer : verdict ? after.requested_by : null,
  }
}

export type HandbackOp = { method: string; params: Record<string, unknown>; result: Record<string, unknown>; events: ObjEvent[] }

export function requestOnHandback(ops: HandbackOp[], release: HandbackOp) {
  if ((release.params.to ?? "parent") !== "parent") return null
  const move = ops.at(-1)
  if (move?.method !== "obj_update" || move.result.kind !== "issue" || move.result.archived_at !== null) return null
  const item = move.result.id
  const assignment = release.events.find((e) => e.item === item && e.type === "assigned")?.changes?.agent
  if (!assignment || assignment.from !== move.result.agent || assignment.to === assignment.from) return null
  const change = move.events.find((e) => e.item === item && e.type === "state")?.changes?.state
  if (change?.to !== "in_review" || typeof item !== "string") return null
  for (let i = ops.length - 2; i >= 0; i--) {
    const { method, params, result, events } = ops[i]!
    if (method !== "obj_put" || result.item !== item) return null
    if (params.type === "link" && params.archived !== true) continue
    if (params.type !== "comment" || params.kind !== "handback" || !events.some((e) => e.type === "commented" && e.record?.id === result.id)) return null
    return { item, from: change.from, comment: result, clientId: params.client_id }
  }
  return null
}

export function handbackReviewer(policy: ObjReviewPolicy | undefined, archived: boolean, states: ObjState[], from: unknown): string | null {
  if (policy?.mode !== "required" || !policy.default_reviewer || archived) return null
  const settled = (id: unknown) => states.some((s) => s.id === id && (s.category === "completed" || s.category === "canceled"))
  return settled(from) || settled("in_review") ? null : policy.default_reviewer
}

export function handbackNotice(body: string, limit: number, notice: string): string {
  const suffix = `\n\n${notice}`
  const encoder = new TextEncoder()
  const { read } = encoder.encodeInto(body, new Uint8Array(limit - encoder.encode(suffix).length))
  return body.slice(0, read) + suffix
}

export function peerReviewGroup(enabled: boolean, caller: string) {
  return enabled ? { sql: "i.id IN (SELECT item FROM obj_reviews WHERE reviewer = ? AND state = 'requested')", args: [caller] } : { sql: "", args: [] }
}

export function reviewDispatch<T>(send: () => T): T | false {
  try {
    return send()
  } catch (error) {
    if (!(error instanceof RelayError) || error.code === "unavailable") throw error
    return false
  }
}
