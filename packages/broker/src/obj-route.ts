import { type ErrorCode, parseObjQuery, RelayError } from "@scp-dev/core"

export interface ObjectiveRoute {
  readonly account: string
  readonly has: (part: string) => boolean
}

export function servesReviews(route: ObjectiveRoute | null | undefined): boolean {
  return !!route?.has("objectives") && route.has("objectives.wake") && route.has("objectives.reviews")
}

type Params = Record<string, unknown>

function object(value: unknown): value is Params {
  return !!value && typeof value === "object" && !Array.isArray(value)
}

export function hasReviewFilter(filter: unknown): boolean {
  const todo = [typeof filter === "string" ? parseObjQuery(filter).filter : filter]
  while (todo.length) {
    const node = todo.pop()
    if (!object(node)) continue
    if ("and" in node || "or" in node) {
      const children = node.and ?? node.or
      if (Array.isArray(children)) for (const child of children) todo.push(child)
    } else if ("not" in node) todo.push(node.not)
    else if (node.field === "review" || node.field === "reviewer") return true
  }
  return false
}

export function reviewMethod(method: string): boolean {
  return method === "obj_reviews" || method === "obj_review_request" || method === "obj_review_decide"
}

export function reviewInput(method: string, params: Params): boolean {
  if (reviewMethod(method) || "reviews" in params) return true
  if (method === "obj_space_create") return object(params.settings) && "review" in params.settings
  if (method === "obj_space_update") return object(params.set) && object(params.set.settings) && "review" in params.set.settings
  return (method === "obj_items" || (method === "obj_put" && params.type === "view")) && hasReviewFilter(params.filter)
}

function checkLegacy(method: string, params: Params) {
  if (reviewMethod(method)) throw new RelayError("method_not_found", `the hub does not serve ${method}`)
  if (reviewInput(method, params)) throw new RelayError("invalid_params", "the hub does not support review options")
}

export function requireOrgPart(route: ObjectiveRoute | null | undefined, method: string, params: Params): void {
  if (!route) throw new RelayError("unavailable", "the hub is not connected", 5)
  if (!route.has("objectives")) throw new RelayError("unavailable", "the hub does not serve objectives")
  if (servesReviews(route)) return
  checkLegacy(method, params)
  if (method !== "obj_batch" || !Array.isArray(params.ops)) return
  params.ops.forEach((op, i) => {
    if (!object(op) || typeof op.method !== "string") return
    try {
      if (op.method === "obj_batch") throw new RelayError("invalid_params", "a batch cannot contain another batch")
      checkLegacy(op.method, object(op.params) ? op.params : {})
    } catch (error) {
      if (error instanceof RelayError) throw new RelayError(error.code, `op ${i}: ${error.message}`, error.retryAfterS, { op: i })
      throw error
    }
  })
}

export type ObjectiveErrorData = { code?: ErrorCode; retry_after?: unknown; op?: unknown; version?: unknown; reason?: unknown }

const reasons = new Set(["review_ineligible", "review_stale", "review_required", "close_first", "reopen_first"])

export function objectiveErrorDetail(data?: ObjectiveErrorData): Record<string, unknown> | undefined {
  const detail: Record<string, unknown> = {}
  if (typeof data?.op === "number" && Number.isInteger(data.op) && data.op >= 0) detail.op = data.op
  if (Number.isInteger(data?.version)) detail.version = data?.version
  if (data?.code === "scope_refused" && typeof data.reason === "string" && reasons.has(data.reason)) detail.reason = data.reason
  return Object.keys(detail).length ? detail : undefined
}

export function relayError(error: { message: string; data?: ObjectiveErrorData }, fallback: ErrorCode): RelayError {
  const { data, message } = error
  const retry = data?.retry_after
  const seconds = typeof retry === "number" && Number.isFinite(retry) && retry >= 0 ? retry : undefined
  return new RelayError(data?.code ?? fallback, message, seconds, objectiveErrorDetail(data))
}
