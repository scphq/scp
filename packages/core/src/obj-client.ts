import type {
  ObjAccess,
  ObjCycleSettings,
  ObjCycleView,
  ObjEvent,
  ObjExternal,
  ObjFilter,
  ObjItemView,
  ObjKind,
  ObjLabel,
  ObjNotification,
  ObjPrincipals,
  ObjRecordType,
  ObjRole,
  ObjReview,
  ObjSort,
  ObjSpaceSettings,
  ObjSpaceView,
  ObjState,
  ObjStatus,
} from "./obj-types"
import { type ErrorCode, RelayError } from "./protocol"

/** sends one `obj_*` call and answers its result, or throws a RelayError with the SCP error code */
export type ObjTransport = (method: string, params: Record<string, unknown>) => Promise<unknown>

/** the settable fields of an item (SPEC 21.2) */
export interface ObjItemFields {
  title?: string
  body?: string
  state?: string
  status?: ObjStatus
  priority?: number | "none" | "urgent" | "high" | "medium" | "low"
  estimate?: number | null
  due?: string | null
  start_on?: string | null
  target_on?: string | null
  labels?: string[]
  owner?: string | null
  agent?: string | null
  parent?: string | null
  cycle?: string | null
  milestone?: string | null
  members?: string[]
  initiatives?: string[]
  rank?: { before?: string; after?: string }
  slug?: string
  archived?: boolean
  ext_key?: string | null
  /** entries by system: an entry replaces that system's, null removes it, other systems stay (SPEC 21.12) */
  external?: Record<string, ObjExternal | null>
}

export interface ObjItemCreate extends ObjItemFields {
  kind: ObjKind
  title: string
  space?: string
  template?: string
  subscribe?: boolean
  created_at?: string
  client_id?: string
}

export type ObjHome = "local" | "org"

export interface ObjItemsQuery {
  space?: string
  spaces?: string[]
  view?: string
  filter?: ObjFilter | string | null
  q?: string
  sort?: ObjSort[]
  cursor?: string | null
  limit?: number
  include_archived?: boolean
  fields?: "body"[]
  count?: boolean
  reviews?: boolean
  home?: ObjHome
}

export type ObjRecord = { id: string; [field: string]: unknown }

export interface ObjContext {
  item: ObjItemView & { body: string }
  reason: ObjItemView["decision_reason"] | null
  question: { text: string; kind: "question" | "status" | "state"; by: string; at: string | null; comment?: string } | null
  last_update: { kind: "handback" | "update" | "answer"; text: string; by: string; at: string | null; health?: string } | null
  prs: ObjRecord[]
  checks_failing: number
  review_pending: number
  activity: ObjEvent[]
  related: (ObjItemView & { relation: string })[]
  related_hidden: number
  agent: {
    principal: ObjPrincipals[string]
    presence: string
    status: { state: string; note: string } | null
    revivable: boolean
    hibernated: boolean
    wake: string | null
    title: string | null
    machine: string | null
    wakeable: "awake" | "waking" | "sleeping" | "unwakeable"
  } | null
  chats: ObjRecord[]
  principals: ObjPrincipals
}

/**
 * a typed client of the objectives methods (SPEC 21), over any transport: a broker connection, a hub, or the HTTP route `/v1/obj/rpc`
 */
export class ObjectivesClient {
  constructor(private readonly transport: ObjTransport) {}

  /** a client of `POST <base>/v1/obj/rpc` with a bearer credential */
  static http(options: { base: string; token?: string; headers?: Record<string, string>; fetch?: typeof fetch }): ObjectivesClient {
    const fetchFn = options.fetch ?? fetch
    let id = 0
    return new ObjectivesClient(async (method, params) => {
      const want = ++id
      const res = await fetchFn(`${options.base.replace(/\/+$/, "")}/v1/obj/rpc`, {
        method: "POST",
        headers: {
          "content-type": "application/json",
          ...(options.token ? { authorization: `Bearer ${options.token}` } : {}),
          ...options.headers,
        },
        body: JSON.stringify({ jsonrpc: "2.0", id: want, method, params }),
      })
      if (!res.ok) throw new RelayError(res.status === 401 ? "unauthorized" : "unavailable", `the objectives route answered ${res.status}`)
      const invalid = () => new RelayError("unavailable", "the objectives route answered something that is not a JSON-RPC response")
      const body = (await res.json().catch(() => null)) as {
        jsonrpc?: unknown
        id?: unknown
        result?: unknown
        error?: { message?: string; data?: { code?: string; retry_after?: number; [k: string]: unknown } }
      } | null
      if (!body || typeof body !== "object" || Array.isArray(body) || body.jsonrpc !== "2.0" || body.id !== want) throw invalid()
      if ("result" in body === "error" in body) throw invalid()
      if ("error" in body) {
        if (!body.error || typeof body.error !== "object" || Array.isArray(body.error)) throw invalid()
        const { code, retry_after: retry, ...detail } = body.error.data ?? {}
        throw new RelayError((code ?? "unavailable") as ErrorCode, body.error.message ?? "refused", retry, detail)
      }
      return body.result
    })
  }

  call<T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    return this.transport(method, params) as Promise<T>
  }

  spaces(params: { space?: string; reviews?: boolean; include_archived?: boolean; home?: ObjHome } = {}) {
    return this.call<{ spaces: ObjSpaceView[]; principals: ObjPrincipals }>("obj_spaces", params)
  }
  spaceCreate(params: {
    slug: string
    key: string
    name?: string
    description?: string
    access?: ObjAccess
    timezone?: string
    cycles?: ObjCycleSettings | null
    settings?: Partial<ObjSpaceSettings>
    org?: boolean
    client_id?: string
  }) {
    return this.call<ObjSpaceView>("obj_space_create", params)
  }
  spaceUpdate(
    space: string,
    set: Partial<Pick<ObjSpaceView, "name" | "description" | "access" | "timezone" | "cycles">> & { settings?: Partial<ObjSpaceSettings>; archived?: boolean },
    options: { reason?: string; client_id?: string } = {},
  ) {
    return this.call<ObjSpaceView>("obj_space_update", { space, set, ...options })
  }
  spaceMember(params: { space: string; principal: string; role?: ObjRole; tree?: boolean; remove?: boolean }) {
    return this.call<ObjSpaceView>("obj_space_member", params)
  }
  create(params: ObjItemCreate & { parent?: string }) {
    return this.call<ObjItemView & { body: string }>("obj_create", params as unknown as Record<string, unknown>)
  }
  update(item: string, set: ObjItemFields, options: { if_version?: number; client_id?: string } = {}) {
    return this.call<ObjItemView & { body: string }>("obj_update", { item, set, ...options })
  }
  get(item: string, include: ("children" | "comments" | "relations" | "links" | "updates" | "events")[] = [], options: { reviews?: boolean } = {}) {
    return this.call<ObjItemView & { body: string; principals: ObjPrincipals; [k: string]: unknown }>("obj_get", {
      item,
      ...options,
      ...(include.length ? { include } : {}),
    })
  }
  items(query: ObjItemsQuery = {}) {
    return this.call<{ items: ObjItemView[]; cursor: string | null; total: number | null; principals: ObjPrincipals }>(
      "obj_items",
      query as Record<string, unknown>,
    )
  }
  reviewRequest(
    item: string,
    reviewer: string,
    options: { if_version: number; if_material: string; if_review: string | null; request_note?: string; client_id?: string },
  ) {
    return this.call<{ review: ObjReview; principals: ObjPrincipals }>("obj_review_request", { item, reviewer, ...options })
  }
  reviewDecide(item: string, review: string, decision: NonNullable<ObjReview["decision"]>, options: { comment?: string; client_id?: string } = {}) {
    return this.call<{ review: ObjReview; principals: ObjPrincipals; wake?: { target: string | null; outcome: string } }>("obj_review_decide", {
      item,
      review,
      decision,
      ...options,
    })
  }
  reviews(item: string, options: { cursor?: string | null; limit?: number } = {}) {
    return this.call<{ reviews: ObjReview[]; cursor: string | null; principals: ObjPrincipals; version: number; material: string; latest_id: string | null }>(
      "obj_reviews",
      { item, ...options },
    )
  }
  claim(item: string, options: { release?: boolean; steal?: boolean } = {}) {
    return this.call<ObjItemView>("obj_claim", { item, ...options })
  }
  release(agent: string, to?: "parent" | "none" | string) {
    return this.call<{ moved: number }>("obj_release", { agent, ...(to ? { to } : {}) })
  }
  put(type: ObjRecordType, fields: Record<string, unknown>) {
    return this.call<ObjRecord>("obj_put", { type, ...fields })
  }
  rm(type: ObjRecordType, id: string, options: { space?: string; move_to?: string } = {}) {
    return this.call<{ removed: true }>("obj_rm", { type, id, ...options })
  }
  /** `removed` adds the removed links or relations of an item, each with `removed_at`; an answer without `removed: true` is from a server that predates the option */
  records(
    type: ObjRecordType,
    container: { space?: string | null; item?: string },
    { removed, ...page }: { cursor?: string | null; limit?: number; removed?: boolean } = {},
  ) {
    return this.call<{ records: ObjRecord[]; cursor: string | null; principals: ObjPrincipals; removed?: true }>("obj_records", {
      type,
      ...container,
      ...page,
      ...(removed ? { removed: true } : {}),
    })
  }
  states(space: string) {
    return this.records("state", { space }) as Promise<{ records: ObjState[] & ObjRecord[]; cursor: null; principals: ObjPrincipals }>
  }
  labels(space: string) {
    return this.records("label", { space }) as Promise<{ records: ObjLabel[] & ObjRecord[]; cursor: string | null; principals: ObjPrincipals }>
  }
  cycles(space: string) {
    return this.records("cycle", { space }) as Promise<{ records: ObjCycleView[] & ObjRecord[]; cursor: string | null; principals: ObjPrincipals }>
  }
  comment(item: string, body: string, options: { kind?: "comment" | "question" | "handback" | "decision"; reply_to?: string } = {}) {
    return this.put("comment", { item, body, ...options })
  }
  relate(item: string, relation: "blocks" | "blocked_by" | "related" | "duplicate", to: string) {
    return this.put("relation", { item, relation, to })
  }
  link(
    item: string,
    url: string,
    fields: { kind?: string; title?: string; meta?: Record<string, unknown>; signal?: "review" | "comment" | "check_failed" } = {},
  ) {
    return this.put("link", { item, url, ...fields })
  }
  subscribe(target: { item: string } | { space: string }, on = true) {
    return this.call<{ subscribed: boolean }>("obj_subscribe", { ...target, on })
  }
  events(space: string, options: { after?: number; item?: string; limit?: number } = {}) {
    return this.call<{ events: ObjEvent[]; cursor: string | null; principals: ObjPrincipals }>("obj_events", { space, ...options })
  }
  inbox(options: { unread?: boolean; archived?: boolean; cursor?: string | null; limit?: number; home?: ObjHome } = {}) {
    return this.call<{ notifications: ObjNotification[]; unread: number; cursor: string | null; principals: ObjPrincipals }>("obj_inbox", options)
  }
  inboxMark(params: {
    ids?: string[]
    all?: boolean
    before?: number | string
    read?: boolean
    archived?: boolean
    snooze_until?: string | null
    home?: ObjHome
  }) {
    return this.call<{ updated: number }>("obj_inbox_mark", params)
  }
  watch(options: { spaces?: string[]; off?: boolean } = {}) {
    return this.call<{ watching: string[] }>("obj_watch", options)
  }
  batch(ops: { method: string; params: Record<string, unknown> }[], client_id?: string) {
    return this.call<{ results: unknown[] }>("obj_batch", { ops, ...(client_id ? { client_id } : {}) })
  }
  context(item: string, options: { events?: number; related?: number; reviews?: boolean } = {}) {
    return this.call<ObjContext>("obj_context", { item, ...options })
  }
  ask(item: string, text: string, wait_s?: number) {
    return this.call<{ ask: ObjRecord; message: string | null; answer: ObjRecord | null; pending: boolean; error?: string }>("obj_ask", {
      item,
      text,
      ...(wait_s ? { wait_s } : {}),
    })
  }
  wake(item: string, options: { note?: string; fresh?: true } = {}) {
    return this.call<{ outcome: "live" | "waking" | "queued" | "fresh" | "throttled"; target: string | null; message?: string; to?: string }>("obj_wake", {
      item,
      ...options,
    })
  }
  chatStart(item: string, options: { at?: number; mode?: "fork" | "seeded" } = {}) {
    return this.call<ObjRecord>("obj_chat_start", { item, ...options })
  }
  chatSend(chat: string, text: string) {
    return this.call<{ id: string; seq: number }>("obj_chat_send", { chat, text })
  }
  chatMessages(chat: string, options: { after?: number; wait_s?: number } = {}) {
    return this.call<{ messages: { seq: number; from: "human" | "chat"; by: string; text: string; at: string }[]; next: number; state: string }>(
      "obj_chat_messages",
      { chat, ...options },
    )
  }
  chatEnd(chat: string, post?: { kind: "comment" | "decision"; text: string }) {
    return this.call<ObjRecord>("obj_chat_end", { chat, ...(post ? { post } : {}) })
  }
  chats(item: string) {
    return this.call<{ chats: ObjRecord[] }>("obj_chats", { item })
  }
}
