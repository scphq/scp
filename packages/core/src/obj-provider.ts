import type { ObjEvent, ObjEventType, ObjItemView } from "./obj-types"
import { type ErrorCode, RelayError } from "./protocol"

const ERROR_CODES = new Set<string>([
  "not_found",
  "inbox_full",
  "rate_limited",
  "loop_guard",
  "data_class_refused",
  "secret_refused",
  "policy_refused",
  "too_large",
  "invalid_params",
  "unauthorized",
  "method_not_found",
  "scope_refused",
  "unavailable",
  "judge_refused",
  "not_live",
  "conflict",
])

/** the optional parts of objectives a server or provider may serve, as `capabilities` name them (SPEC 21.11) */
export const OBJ_PARTS = ["objectives.context", "objectives.chat", "objectives.ask", "objectives.wake", "objectives.cycles", "objectives.views"] as const

export function objParts(reviews: boolean): readonly string[] {
  return reviews ? [...OBJ_PARTS, "objectives.reviews"] : OBJ_PARTS
}

/** the caller a host authenticated, as a provider sees it: never a credential of the caller */
export interface ObjProviderCaller {
  principal: string
  kind: "agent" | "human" | "member"
  name: string
  steward: boolean
  read_only: boolean
}

/** an event a provider reports: the host sends it to the watchers among `readers` (principal ids) and to stewards */
export interface ObjProviderEvent {
  type: "event"
  space: string
  seq: number
  event: ObjEvent
  item?: ObjItemView
  readers: string[]
}

/** a message a provider asks the host to deliver (an event's message to an agent, a wake, an ask): the host's send checks apply */
export interface ObjProviderMessage {
  type: "message"
  /** the frame's id: the host delivers each id once */
  id?: string
  from: string | null
  to: string
  kind: "request" | "message" | "status"
  text: string
  thread: string
  via: string | null
  obj: { space: string; item: string; seq: number; type: ObjEventType } | null
}

/** a side chat the provider asks the host to start or stop on the source endpoint's machine (SPEC 21.10, Appendix I) */
export interface ObjProviderChat {
  type: "chat_start" | "chat_end"
  chat: string
  source?: string
  endpoint?: string
  mode?: string
  seed?: string
  item?: string
  at_seq?: number
  token?: string
}

/** a side chat message, for the host's watchers that may read the chat (`readers`) */
export interface ObjProviderChatMessage {
  type: "chat_message"
  chat: string
  message: unknown
  readers: string[]
}

/** the ordinary messages of a purged side chat's thread, which the host deletes */
export interface ObjProviderPurge {
  type: "purge"
  thread: string
}

export type ObjProviderFrame = ObjProviderEvent | ObjProviderMessage | ObjProviderChat | ObjProviderChatMessage | ObjProviderPurge

type ProviderOps = { version: 1; home: string }
const PRIVATE_METHODS = new Set(["provider_send", "provider_idem_store", "provider_grant_map"])
const record = (v: unknown): v is Record<string, unknown> => !!v && typeof v === "object" && !Array.isArray(v)
const nonempty = (v: unknown): v is string => typeof v === "string" && v.length > 0

function binding(value: unknown): ProviderOps | undefined {
  if (value === undefined) return
  if (record(value) && Number.isSafeInteger(value.version)) {
    if (value.version !== 1) return
    if (typeof value.home === "string" && /^h_[0-9a-f]{32}$/.test(value.home)) return { version: 1, home: value.home }
  }
  throw new RelayError("unavailable", "invalid provider_ops advertisement")
}

export function finalSend(value: unknown): value is Record<string, unknown> {
  if (!record(value)) return false
  if ("seq" in value) return Number.isSafeInteger(value.seq) && Number(value.seq) > 0 && nonempty(value.id) && Object.keys(value).length === 2
  if (
    !record(value.ask) ||
    !nonempty(value.ask.id) ||
    value.answer !== null ||
    Object.keys(value).some((k) => !["ask", "message", "answer", "pending", "error", "held"].includes(k))
  )
    return false
  if (nonempty(value.message)) return value.pending === true && !("held" in value || "error" in value)
  return value.message === null && value.pending === false && ((value.held === true && !("error" in value)) || (nonempty(value.error) && !("held" in value)))
}

function validAnswer(method: string, params: Record<string, unknown>, value: unknown): boolean {
  if (!record(value)) return false
  if (method === "provider_idem_store")
    return Object.keys(value).length === 1 && (value.status === "stale" || value.status === (params.result === null ? "forgotten" : "stored"))
  if (method === "provider_grant_map") {
    const m = value.mapping
    return m === null || (record(m) && nonempty(m.item) && nonempty(m.short_id) && nonempty(m.address))
  }
  const { op_id, state, expires_at, result } = value
  if (
    typeof expires_at !== "string" ||
    !/^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(?:\.\d+)?Z$/.test(expires_at) ||
    !Number.isFinite(Date.parse(expires_at)) ||
    !record(result)
  )
    return false
  const { duplicate, send, ...out } = result
  const ask = params.method === "obj_ask"
  if (ask ? !record(out.ask) || !nonempty(out.ask.id) : !Number.isSafeInteger(out.seq) || Number(out.seq) < 1) return false
  if (state === "legacy") {
    if (op_id !== null || duplicate !== true) return false
  } else if (typeof op_id !== "string" || !/^s_[0-9a-f]{32}$/.test(op_id) || (state !== "planned" && state !== "stored")) return false
  if (state === "stored" || (state === "legacy" && send === undefined)) return duplicate === true && send === undefined && finalSend(out)
  return (
    (duplicate === undefined || duplicate === true) &&
    record(send) &&
    nonempty(send.to) &&
    (send.address === null || nonempty(send.address)) &&
    nonempty(send.text) &&
    nonempty(send.thread) &&
    (ask
      ? send.comment === (out.ask as { id: string }).id && out.answer === null && out.pending === true && Object.keys(out).length === 3
      : Object.keys(out).length === 1)
  )
}

/**
 * where a broker or hub sends every `obj_*` call. The provider enforces permissions from the authenticated caller it is given; the host never
 * forwards the caller's own credentials. A provider that cannot answer fails calls `unavailable`, and the host never falls back to another store
 */
export interface ObjectivesProvider {
  readonly name: string
  /** The configured destination, including the path, used to pin work before startup. */
  readonly destination?: string
  providerOps?(): ProviderOps | undefined
  /** the optional parts it serves, of {@link OBJ_PARTS} */
  capabilities(): readonly string[]
  /** its limits, reported in `hello` beside the host's */
  limits(): Record<string, number>
  call(caller: ObjProviderCaller, method: string, params: Record<string, unknown>): Promise<unknown>
  /** live events and messages, from the cursor `store` keeps, which the host persists; returns a function that stops them */
  subscribe?(listener: (frame: ObjProviderFrame) => void, store?: { get(): string | null; set(cursor: string): void }): () => void
  /** reads the provider's parts and limits before the host's first `hello` */
  start?(): Promise<void>
  /** this host's principals, so the provider can enforce section 21.6 for them (Appendix I) */
  syncPrincipals?(records: Record<string, unknown>[]): Promise<void>
  close?(): Promise<void>
}

export interface HttpProviderOptions {
  /** the provider's base URL: `<url>/rpc`, `<url>/capabilities` and `<url>/events` */
  url: string
  /** the provider's own secret, read from a file or an environment variable by the caller; sent as a bearer, never logged */
  secret: () => string | Promise<string>
  fetch?: typeof fetch
  /** how long a call may take, in ms (default 15000) */
  timeoutMs?: number
  log?: (line: string) => void
}

const CALLER_HEADER = "x-scp-obj-caller"

/**
 * the reference external provider: JSON-RPC over HTTP to a service of the user's own (SPEC appendix I). Events come from a long poll of
 * `<url>/events`
 */
export class HttpObjectivesProvider implements ObjectivesProvider {
  readonly name: string
  readonly destination: string
  private ops: ProviderOps | undefined
  private parts: string[] = []
  private providerLimits: Record<string, number> = {}
  private ready: Promise<void> | null = null
  private readonly fetchFn: typeof fetch
  private nextId = 0

  constructor(private readonly options: HttpProviderOptions) {
    const url = new URL(options.url)
    const loopback = url.hostname === "127.0.0.1" || url.hostname === "localhost" || url.hostname === "[::1]"
    if (url.protocol !== "https:" && !(url.protocol === "http:" && loopback))
      throw new Error("an objectives provider is reached over https, or http on this machine only")
    this.destination = this.base("")
    this.name = `http ${url.origin}`
    this.fetchFn = options.fetch ?? fetch
  }

  private base(path: string): string {
    return `${this.options.url.replace(/\/+$/, "")}${path}`
  }

  private async request(path: string, init: RequestInit = {}, caller?: ObjProviderCaller, timeoutMs = this.options.timeoutMs ?? 15_000): Promise<Response> {
    const headers: Record<string, string> = { authorization: `Bearer ${await this.options.secret()}` }
    if (init.body) headers["content-type"] = "application/json"
    if (caller) headers[CALLER_HEADER] = JSON.stringify(caller)
    let res: Response
    try {
      res = await this.fetchFn(this.base(path), { ...init, headers, redirect: "manual", signal: AbortSignal.timeout(timeoutMs) })
    } catch {
      throw new RelayError("unavailable", `the objectives provider at ${new URL(this.options.url).origin} cannot be reached`, 5)
    }
    if (res.status >= 300 && res.status < 400)
      throw new RelayError("unavailable", `the objectives provider answered a redirect (${res.status}), which is not followed`)
    return res
  }

  /** reads the provider's parts and limits once; calls wait for it */
  start(): Promise<void> {
    this.ready ??= (async () => {
      const res = await this.request("/capabilities")
      if (!res.ok) throw new RelayError("unavailable", `the objectives provider answered ${res.status}`, 5)
      const body = (await res.json().catch(() => null)) as { capabilities?: unknown; limits?: unknown; provider_ops?: unknown } | null
      if (!body || typeof body !== "object") throw new RelayError("unavailable", "the objectives provider's capabilities are not JSON", 5)
      this.ops = binding(body.provider_ops)
      this.parts = Array.isArray(body.capabilities) ? body.capabilities.filter((c): c is string => typeof c === "string" && c !== "provider_ops") : []
      this.providerLimits =
        body.limits && typeof body.limits === "object"
          ? Object.fromEntries(Object.entries(body.limits as Record<string, unknown>).filter((e): e is [string, number] => typeof e[1] === "number"))
          : {}
    })().catch((error) => {
      this.ready = null
      throw error
    })
    return this.ready
  }

  providerOps(): ProviderOps | undefined {
    return this.ops
  }

  capabilities(): readonly string[] {
    return this.parts
  }

  limits(): Record<string, number> {
    return this.providerLimits
  }

  async call(caller: ObjProviderCaller, method: string, params: Record<string, unknown>): Promise<unknown> {
    await this.start()
    const operation = PRIVATE_METHODS.has(method)
    if (operation && (!this.ops || params.home !== this.ops.home)) throw new RelayError("unavailable", "the provider binding changed")
    const wait = typeof params.wait_s === "number" && params.wait_s > 0 ? Math.min(params.wait_s, 60) * 1000 : 0
    const id = ++this.nextId
    const res = await this.request(
      "/rpc",
      { method: "POST", body: JSON.stringify({ jsonrpc: "2.0", id, method, params }) },
      caller,
      (this.options.timeoutMs ?? 15_000) + wait,
    )
    if (res.status >= 500 || res.status === 401 || res.status === 403)
      throw new RelayError("unavailable", `the objectives provider answered ${res.status}`, res.status >= 500 ? 5 : undefined)
    let body: {
      jsonrpc?: unknown
      id?: unknown
      result?: unknown
      error?: { message?: unknown; data?: { code?: unknown; retry_after?: unknown; [k: string]: unknown } }
    }
    const invalid = () => new RelayError("unavailable", "the objectives provider answered something that is not a JSON-RPC response")
    try {
      body = (await res.json()) as typeof body
    } catch {
      throw invalid()
    }
    if (!body || typeof body !== "object" || Array.isArray(body) || body.jsonrpc !== "2.0" || body.id !== id) throw invalid()
    if ("result" in body === "error" in body) throw invalid()
    if ("error" in body) {
      if (!body.error || typeof body.error !== "object" || Array.isArray(body.error)) throw invalid()
      const { code, retry_after: retry, ...detail } = body.error.data ?? {}
      if (operation && code === "method_not_found") throw new RelayError("unavailable", "the advertised provider operation is missing")
      throw new RelayError(
        (typeof code === "string" && ERROR_CODES.has(code) ? code : "unavailable") as ErrorCode,
        typeof body.error.message === "string" ? body.error.message.slice(0, 500) : "the objectives provider refused the call",
        typeof retry === "number" ? retry : undefined,
        detail,
      )
    }
    if (operation && !validAnswer(method, params, body.result)) throw new RelayError("unavailable", "invalid provider operation answer")
    return body.result
  }

  async syncPrincipals(records: Record<string, unknown>[]): Promise<void> {
    await this.start()
    const res = await this.request("/principals", { method: "POST", body: JSON.stringify({ principals: records }) })
    if (!res.ok) throw new RelayError("unavailable", `the objectives provider answered ${res.status} to the principals`, 5)
  }

  subscribe(listener: (frame: ObjProviderFrame) => void, store?: { get(): string | null; set(cursor: string): void }): () => void {
    let stopped = false
    let cursor = store?.get() ?? ""
    const loop = async () => {
      let backoff = 1000
      while (!stopped) {
        try {
          const res = await this.request(`/events?after=${encodeURIComponent(cursor)}&wait_s=25`, {}, undefined, 35_000)
          if (!res.ok) throw new Error(`events answered ${res.status}`)
          const body = (await res.json()) as { frames?: unknown; cursor?: unknown }
          if (stopped) return
          for (const frame of Array.isArray(body.frames) ? body.frames : []) if (frame && typeof frame === "object") listener(frame as ObjProviderFrame)
          if (typeof body.cursor === "string" && body.cursor !== cursor) {
            cursor = body.cursor
            store?.set(cursor)
          }
          backoff = 1000
        } catch (error) {
          if (stopped) return
          this.options.log?.(`objectives provider events: ${error instanceof Error ? error.message : String(error)}`)
          await new Promise((r) => setTimeout(r, backoff))
          backoff = Math.min(backoff * 2, 60_000)
        }
      }
    }
    void loop()
    return () => {
      stopped = true
    }
  }
}

/** the default provider: this host's own storage-backed engine, behind the same interface */
export class LocalObjectivesProvider implements ObjectivesProvider {
  readonly name = "local"
  constructor(
    private readonly engine: {
      call(
        caller: { principal: string; kind: "agent" | "human" | "member"; steward: boolean; readOnly?: boolean },
        method: string,
        params: Record<string, unknown>,
      ): unknown
      limits: Record<string, number>
      readonly reviewsEnabled?: boolean
    },
  ) {}

  capabilities(): readonly string[] {
    return objParts(this.engine.reviewsEnabled === true)
  }

  limits(): Record<string, number> {
    return this.engine.limits
  }

  async call(caller: ObjProviderCaller, method: string, params: Record<string, unknown>): Promise<unknown> {
    return this.engine.call(
      { principal: caller.principal, kind: caller.kind, steward: caller.steward, ...(caller.read_only ? { readOnly: true } : {}) },
      method,
      params,
    )
  }
}
