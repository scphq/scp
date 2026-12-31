import {
  applyRedactions,
  type Decided,
  DEFAULT_JUDGE_BUDGET,
  decidedKey,
  findSecret,
  type HoldRelease,
  HttpJudgeClient,
  JUDGE_PROMPT_VERSION,
  isTopicAddress,
  type JudgeAuditDetail,
  judgeBoundary,
  type JudgeClient,
  type JudgeModelConfig,
  type JudgePolicy,
  LIMITS,
  mergeVerdicts,
  newId,
  newJudgeStats,
  type ObjTag,
  one,
  type Published,
  RelayError,
  runJudge,
  type SendParams,
  type SendResult,
  sha256Hex,
  type Sql,
  type Verdict,
  VerdictCache,
} from "@scp-dev/core"
import type { FederatedCore } from "./federation"

export type JudgeClientFactory = (model: JudgeModelConfig, key: () => Promise<string>) => JudgeClient
/** `machine`: the hub machine a direct client's unqualified addresses resolve on */
/** where a send came from; `obj` is the objectives envelope an ask's message is stored with, before it is routed */
/** `decided`: the decision or choice the broker checked at the send's entry (SPEC 7.14) */
export type Origin = {
  tty?: boolean
  unverified?: boolean
  machine?: string | null
  obj?: ObjTag
  objHolder?: ReturnType<FederatedCore["objectiveHolder"]>
  objHold?: { createdAt: number; drop(): void }
  objectives?: boolean
  /** Set by the broker when delivery committed the ask link with this message. */
  recordedAsk?: string
  release?: HoldRelease & { id?: string; forwarding(): () => void }
  decided?: Decided
}
export class ObjectiveHolderChanged extends RelayError {
  constructor() {
    super("not_found", "message not delivered because the objectives recipient changed")
  }
}
/** Pass the origin through to core.send or core.publish so a release commits with its delivery. */
export type Deliver = (from: string, params: SendParams, origin: Origin) => Promise<SendResult>

/** A committed ask can already have an answer. Reporting a refusal now would invite a second send. */
export function notifyAfterSend(committedAsk: boolean, log: (line: string) => void, notify: () => void): void {
  try {
    notify()
  } catch (error) {
    if (!committedAsk) throw error
    log(`Objectives ask notification failed (${error instanceof Error ? error.name : "error"})`)
  }
}

export interface JudgeGateOptions {
  sql: Sql
  core: FederatedCore
  now: () => number
  /** where key_env is read */
  env: Record<string, string | undefined>
  client?: JudgeClientFactory | undefined
  log: (line: string) => void
  /** an endpoint got a notice */
  wake: (endpoint: string) => void
  /** a status notice to a hold's sender; default core.judgeNotice, then wake */
  notice?: ((endpoint: string, text: string, hold: string) => void) | undefined
  afterRelease?: (notify: () => void, hold: string) => void
  /** runs fn where the sender's unqualified addresses resolve (default: as it is) */
  within?: (<T>(origin: Origin, fn: () => T) => T) | undefined
  /** the reader of a model's key_file; without one a key_file model judges with the prefilter only */
  keyFile?: ((path: string) => (() => Promise<string>) | null) | undefined
  /** overrides of {@link JUDGE_LIMITS}; `Infinity` disables a cap */
  limits?: Partial<JudgeLimits> | undefined
  /** a hold expired or lost its objectives recipient */
  expired?: ((id: string) => void) | undefined
  /** whether a configured hub link has not named this account yet, so an address of "another" account may be this one: such a send is refused, not judged elsewhere */
  accountUnknown?(): boolean
  /** Stores an ask's compatibility record in the same transaction as the hold. */
  holdAsk?: (id: string, tag: ObjTag, insert: () => void) => void
}

/** judged sends per sender and lineage tree, and a sender's waiting holds */
export interface JudgeLimits {
  endpointPerMinute: number
  endpointPerHour: number
  treePerMinute: number
  treePerHour: number
  heldPerSender: number
}

/** held sends never reach the send's rate limits, so they are capped here */
export const JUDGE_LIMITS: Readonly<JudgeLimits> = {
  endpointPerMinute: Infinity,
  endpointPerHour: Infinity,
  treePerMinute: Infinity,
  treePerHour: Infinity,
  heldPerSender: 100,
}

interface HoldRow {
  id: string
  from_ep: string
  params: string
  origin: string
  verdict: string
  created_at: number
  expires_at: number
  state: "held" | "releasing" | "released" | "refused" | "expired"
  claim: string | null
  by: string | null
  resolved_at: number | null
}

type StoredVerdict = Verdict & { boundary: string; to: string[] }

/** a hold as the human's review lists it: never the body */
export interface HoldView {
  id: string
  from: string
  to: string[]
  state: HoldRow["state"]
  created_at: string
  expires_at: string
  categories: string[]
  reason: string
  boundary: string
  source: Verdict["source"]
  bytes: number
  by: string | null
  resolved_at: string | null
}

const iso = (ms: number | null) => (ms === null ? null : new Date(ms).toISOString())

/**
 * a judge in front of a relay's sends (the broker's policy `judge`, or a hosted hub's) (policy `judge`): shadow judges after delivery and only audits; enforce judges before delivery and passes,
 * redacts, refuses or holds. Holds wait in `judge_holds` for the human at a terminal; their body is purged once resolved or expired
 */
/** what marks an audit row as about the topic a publish goes to */
function topicOf(to: unknown): { topic?: string } {
  return isTopicAddress(to) ? { topic: String(to).trim() } : {}
}

export class JudgeGate {
  readonly stats = newJudgeStats()
  private policy: JudgePolicy | undefined
  private version = ""
  private client: JudgeClient | null = null
  private readonly cache = new VerdictCache()
  private readonly shadows = new Set<Promise<void>>()
  /** judged sends in the last hour per budget: `ep:<id>`, `tree:<root id>` and `*` for the whole broker */
  private readonly spent = new Map<string, number[]>()
  private readonly limits: Readonly<JudgeLimits>

  constructor(private readonly o: JudgeGateOptions) {
    this.limits = { ...JUDGE_LIMITS, ...o.limits }
    o.sql.all(
      `CREATE TABLE IF NOT EXISTS judge_holds (id TEXT PRIMARY KEY, from_ep TEXT NOT NULL, params TEXT NOT NULL, origin TEXT NOT NULL, verdict TEXT NOT NULL,
       created_at INTEGER NOT NULL, expires_at INTEGER NOT NULL, state TEXT NOT NULL, by TEXT, resolved_at INTEGER, claim TEXT)`,
    )
    if (!JudgeGate.hasClaim(o.sql)) o.sql.all("ALTER TABLE judge_holds ADD COLUMN claim TEXT")
    o.sql.all("CREATE INDEX IF NOT EXISTS judge_holds_sender ON judge_holds(from_ep, state)")
    o.sql.all("CREATE INDEX IF NOT EXISTS judge_holds_state ON judge_holds(state, created_at)")
    o.sql.all(
      `CREATE TABLE IF NOT EXISTS judge_sent (from_ep TEXT NOT NULL, client_id TEXT NOT NULL, fingerprint TEXT NOT NULL, result TEXT NOT NULL, created_at INTEGER NOT NULL,
       PRIMARY KEY (from_ep, client_id))`,
    )
  }

  private static hasClaim(sql: Sql): boolean {
    return sql.all<{ name: string }>("PRAGMA table_info(judge_holds)").some((c) => c.name === "claim")
  }

  /** Once per store startup. Older claims and interrupted forwards have no proof of rollback. */
  static recover(sql: Sql): void {
    if (JudgeGate.hasClaim(sql)) sql.all("UPDATE judge_holds SET state = 'held', claim = NULL WHERE state = 'releasing' AND claim IS NOT NULL")
  }

  /** the policy's judge section; a model client only when its key is readable, else the prefilter alone */
  configure(policy: JudgePolicy | undefined): void {
    this.policy = policy
    this.version = policy ? sha256Hex(JSON.stringify(policy)) : ""
    this.client = null
    const model = policy?.model
    if (!policy || policy.mode === "off" || !model) return
    const key = this.keyReader(model)
    if (!key) {
      this.o.log(
        `relay broker: the judge model's key (${model.key_env ? `key_env ${model.key_env}` : `key_file ${model.key_file}`}) is not readable; judging with the prefilter only`,
      )
      return
    }
    this.client = (this.o.client ?? ((m, k) => new HttpJudgeClient({ model: m.id, effort: m.effort, key: k })))(model, key)
  }

  private keyReader(model: JudgeModelConfig): (() => Promise<string>) | null {
    if (model.key_env) {
      const name = model.key_env
      return this.o.env[name] ? async () => this.o.env[name] ?? "" : null
    }
    return this.o.keyFile?.(model.key_file!) ?? null
  }

  /** resolves once every shadow judgement started so far finished */
  async settled(): Promise<void> {
    await Promise.all([...this.shadows])
  }

  notifyAfterSend(committedAsk: boolean, notify: () => void): void {
    notifyAfterSend(committedAsk, this.o.log, notify)
  }

  async send(from: string, params: SendParams, origin: Origin, deliver: Deliver): Promise<SendResult> {
    if (typeof params.client_id === "string") {
      const held = this.heldRetry(from, params, origin.decided)
      if (held) return held
    }
    const policy = this.policy
    const body = params.body
    if (
      !policy ||
      policy.mode === "off" ||
      typeof body !== "string" ||
      new TextEncoder().encode(body).length > LIMITS.bodyBytes ||
      (!origin.decided && findSecret(body))
    )
      return deliver(from, params, origin)
    const targets = Array.isArray(params.to) ? params.to : [params.to]
    if (targets.some((to) => this.o.core.foreignAccount(to) !== null)) {
      if (policy.mode === "enforce" && !this.o.accountUnknown?.()) {
        this.o.core.auditJudge("judge_skipped", from, null, {
          side: "local",
          boundary: "other account",
          prompt_version: JUDGE_PROMPT_VERSION,
          categories: [],
          sha256: sha256Hex(body),
          verdict: "skipped",
          reason: "other_account_judged_by_hub",
          to: targets.map(String),
        })
      }
      return deliver(from, params, origin)
    }
    if (policy.mode === "shadow") {
      const result = await deliver(from, params, origin)
      if (!result.duplicate) this.shadow(policy, from, params, origin, result.id)
      return result
    }
    const { groups, tree } = this.boundaries(policy, from, params, origin)
    if (!groups.size) {
      const before = params.client_id !== undefined && isTopicAddress(params.to) ? this.seen(from, params, origin.decided) : undefined
      return before ?? deliver(from, params, origin)
    }
    const ttl = params.ttl_s ?? LIMITS.ttlDefaultS
    if (!Number.isInteger(ttl) || ttl < 1 || ttl > LIMITS.ttlMaxS) throw new RelayError("invalid_params", `ttl_s must be 1 to ${LIMITS.ttlMaxS}`)
    const seen = params.client_id === undefined ? undefined : this.seen(from, params, origin.decided)
    if (seen) return seen
    const waiting = one<{ n: number }>(this.o.sql, "SELECT COUNT(*) AS n FROM judge_holds WHERE from_ep = ? AND state IN ('held', 'releasing')", from)!.n
    if (waiting >= this.limits.heldPerSender)
      throw new RelayError("rate_limited", `${waiting} of your messages wait for review by your human; send more once they released or refused some`, 3600)
    this.spend(policy, from, tree)
    const sender = [from]
    const untrack = this.o.core.trackMailEndpoints(sender)
    let verdict: Verdict
    try {
      verdict = await this.judge(policy, from, body, groups)
    } finally {
      untrack()
    }
    from = sender[0]!
    if (!this.o.core.objEndpointLive(from)) throw new RelayError("unauthorized", "endpoint released")
    const detail = this.detail(verdict, params, groups)
    // shortcut: a decision or choice the judge would hold or redact is refused instead; upgrade to reviewable holds that show and purge the decision
    switch (origin.decided && verdict.verdict !== "pass" ? "refuse" : verdict.verdict) {
      case "refuse":
        this.o.core.auditJudge("judge_refuse", from, null, detail)
        throw new RelayError(
          "judge_refused",
          `the relay judge refused this message (local; ${verdict.categories.join(", ") || "no category"}): ${verdict.reason}`,
          undefined,
          {
            side: "local",
            categories: verdict.categories,
            reason: verdict.reason,
          },
        )
      case "hold":
        return this.hold(from, params, origin, verdict, groups, detail)
      case "redact": {
        const applied = applyRedactions(body, verdict.redactions)
        const delivered = await deliver(from, { ...params, body: applied.text }, origin)
        const redacted = { n: applied.n, kinds: applied.kinds }
        return this.recordDelivery(from, params, { ...delivered, redacted }, { ...detail, redacted })
      }
      case "pass": {
        const result = await deliver(from, params, origin)
        return this.recordDelivery(from, params, result, detail, origin.decided)
      }
    }
  }

  private recordDelivery(from: string, params: SendParams, result: SendResult, detail: JudgeAuditDetail, decided?: Decided): SendResult {
    const event = detail.source === "error" ? "judge_skipped" : detail.redacted ? "judge_redact" : null
    if (event) {
      try {
        this.o.core.auditJudge(event, from, result.id, detail)
      } catch (error) {
        this.logDeliveryFailure("audit", result.id, error)
      }
    }
    this.rememberDelivered(from, params, result, decided)
    return result
  }

  private rememberDelivered(from: string, params: SendParams, result: SendResult, decided?: Decided): void {
    try {
      this.remember(from, params, result, decided)
    } catch (error) {
      this.logDeliveryFailure("judge_sent", result.id, error)
    }
  }

  private logDeliveryFailure(step: string, id: string, error: unknown): void {
    try {
      this.o.log(`judge ${step} failed for message ${id} (${error instanceof Error ? error.name : "error"})`)
    } catch {}
  }

  private heldRetry(from: string, params: SendParams, decided?: Decided): SendResult | undefined {
    const held = one<{ id: string; params: string }>(
      this.o.sql,
      `SELECT id, params FROM judge_holds WHERE from_ep = ? AND state IN ('held', 'releasing') AND json_extract(params, '$.client_id') = ?`,
      from,
      params.client_id!,
    )
    if (!held) return undefined
    checkRetry(params, fingerprint(JSON.parse(held.params) as SendParams), decided)
    return heldResult(held.id, params)
  }

  private seen(from: string, params: SendParams, decided?: Decided): SendResult | undefined {
    const sent = one<{ fingerprint: string; result: string }>(
      this.o.sql,
      `SELECT fingerprint, result FROM judge_sent WHERE from_ep = ? AND client_id = ? AND created_at > ?`,
      from,
      params.client_id!,
      this.o.now() - LIMITS.idempotencyS * 1000,
    )
    if (!sent) return undefined
    checkRetry(params, sent.fingerprint, decided)
    return { ...(JSON.parse(sent.result) as SendResult), duplicate: true }
  }

  private remember(from: string, params: SendParams, result: SendResult | Published, decided?: Decided): void {
    if (params.client_id !== undefined && !result.duplicate) {
      this.o.sql.all(
        `INSERT OR REPLACE INTO judge_sent (from_ep, client_id, fingerprint, result, created_at) VALUES (?, ?, ?, ?, ?)`,
        from,
        params.client_id,
        fingerprint(params, decided),
        JSON.stringify(result),
        this.o.now(),
      )
    }
  }

  /**
   * a judged send counts before any model call against its sender's, its lineage tree's and the whole broker's budget, since refused and
   * held sends never reach the send's own limits, and a new handle or a helper process must not bring a fresh budget
   */
  private spend(policy: JudgePolicy, from: string, tree: string): void {
    const now = this.o.now()
    const global = policy.budget ?? DEFAULT_JUDGE_BUDGET
    const budgets: [key: string, perMinute: number, perHour: number, what: string][] = [
      [`ep:${from}`, this.limits.endpointPerMinute, this.limits.endpointPerHour, "from this endpoint"],
      [`tree:${tree}`, this.limits.treePerMinute, this.limits.treePerHour, "from this lineage tree"],
      ["*", global.per_minute, global.per_hour, "on this broker"],
    ]
    const recent = budgets.map(([key]) => (this.spent.get(key) ?? []).filter((at) => at > now - 3_600_000))
    budgets.forEach(([key, perMinute, perHour, what], i) => {
      for (const [limit, windowS] of [
        [perMinute, 60],
        [perHour, 3600],
      ] as const) {
        const inWindow = recent[i]!.filter((at) => at > now - windowS * 1000)
        if (inWindow.length >= limit) {
          this.spent.set(key, recent[i]!)
          throw new RelayError(
            "rate_limited",
            `${limit} judged messages ${what} in ${windowS} s`,
            Math.max(1, Math.ceil((inWindow[0]! + windowS * 1000 - now) / 1000)),
          )
        }
      }
    })
    for (const [i, [key]] of budgets.entries()) this.spent.set(key, [...recent[i]!, now])
  }

  /** how many budgets are tracked (idle ones are evicted by the sweep) */
  budgetKeys(): number {
    return this.spent.size
  }

  /** whether the judge enforces a boundary between `from` and `to`: a message between them is judged before it is delivered */
  crosses(from: string, to: string): boolean {
    const policy = this.policy
    if (policy?.mode !== "enforce") return false
    const { sender, recipient } = this.o.core.judgePair(from, to)
    return judgeBoundary(policy, sender, recipient) !== null
  }

  /** the held messages, newest first, without bodies */
  holds(state?: string): HoldView[] {
    const rows = state
      ? this.o.sql.all<HoldRow>(`SELECT * FROM judge_holds WHERE state = ? ORDER BY created_at DESC, rowid DESC LIMIT 200`, state)
      : this.o.sql.all<HoldRow>(`SELECT * FROM judge_holds ORDER BY created_at DESC, rowid DESC LIMIT 200`)
    return rows.map((row) => this.view(row))
  }

  /** one hold with its body and the judge's redactions while it waits */
  show(id: string): HoldView & { body?: string; redactions?: { quote?: string; kind: string }[] } {
    const row = this.row(id)
    const params = JSON.parse(row.params) as Partial<SendParams>
    const verdict = JSON.parse(row.verdict) as StoredVerdict
    return { ...this.view(row), ...(typeof params.body === "string" ? { body: params.body } : {}), redactions: verdict.redactions }
  }

  /** delivers a held message as its sender, as stored or redacted: scope, policy and limits are checked again by the send itself */
  async release(id: string, options: { redacted?: boolean; by: string }, deliver: Deliver): Promise<SendResult> {
    const claim = newId("claim", this.o.now())
    const row = one<HoldRow>(
      this.o.sql,
      `UPDATE judge_holds SET state = 'releasing', claim = ? WHERE id = ? AND state = 'held' AND expires_at > ? RETURNING *`,
      claim,
      id,
      this.o.now(),
    )
    if (!row) throw this.notHeld(id)
    let params: SendParams
    let verdict: StoredVerdict
    let redacted: { n: number; kinds: string[] } | undefined
    let result: SendResult
    let origin: Origin
    let remembered = false
    try {
      // a hold from before decisions may keep these members: never a checked decision or choice
      const { decision: _decision, choice: _choice, ...kept } = JSON.parse(row.params) as SendParams
      params = kept as SendParams
      verdict = JSON.parse(row.verdict) as StoredVerdict
      let sent = params
      if (options.redacted) {
        const applied = applyRedactions(params.body ?? "", verdict.redactions)
        if (!applied.n) throw new RelayError("invalid_params", `hold ${id} has no redactions: release it as it is or refuse it`)
        sent = { ...params, body: applied.text }
        redacted = { n: applied.n, kinds: applied.kinds }
      }
      const { decided: _decided, ...stored } = JSON.parse(row.origin) as Origin
      origin = stored
      origin.objHold = {
        createdAt: row.created_at,
        drop: () => {
          this.resolve(row, "refused", options.by)
          this.o.expired?.(id)
        },
      }
      origin.release = {
        id,
        resolve: () => this.resolve(row, "released", options.by),
        remember: (delivery) => {
          // Ask receipts are best effort. A contact publish still needs its settled counts.
          if (origin.obj?.comment || ("contacts" in delivery && delivery.contacts?.length)) return
          this.remember(row.from_ep, params, redacted ? { ...delivery, redacted } : delivery)
          remembered = true
        },
        forwarding: () => {
          const updated = one(
            this.o.sql,
            `UPDATE judge_holds SET claim = NULL WHERE id = ? AND state = 'releasing' AND claim = ? AND expires_at > ? RETURNING id`,
            id,
            claim,
            this.o.now(),
          )
          if (!updated) throw new RelayError("not_found", `no held message ${id}`)
          row.claim = null
          return () => {
            this.o.sql.all(`UPDATE judge_holds SET state = 'held' WHERE id = ? AND state = 'releasing' AND claim IS NULL`, id)
          }
        },
      }
      result = await deliver(row.from_ep, sent, origin)
    } catch (error) {
      if (error instanceof ObjectiveHolderChanged) throw error
      this.o.sql.all(`UPDATE judge_holds SET state = 'held', claim = NULL WHERE id = ? AND state = 'releasing' AND claim = ?`, id, claim)
      throw error
    }
    if (redacted) result = { ...result, redacted }
    const afterRelease = (notify: () => void) =>
      this.o.afterRelease ? this.o.afterRelease(notify, id) : notifyAfterSend(!!origin.obj?.comment, this.o.log, notify)
    if (!remembered) {
      if (this.o.afterRelease) afterRelease(() => this.remember(row.from_ep, params, result))
      else this.rememberDelivered(row.from_ep, params, result)
    }
    afterRelease(() =>
      this.o.core.auditJudge("judge_override", row.from_ep, id, {
        ...this.storedDetail(row, verdict),
        by: options.by,
        action: redacted ? "release_redacted" : "release",
        ...(redacted ? { redacted } : {}),
      }),
    )
    afterRelease(() =>
      this.tell(
        row,
        `relay: your message held for review as ${id} was released by your human${redacted ? " with redactions" : ""} and delivered as ${result.id}`,
        !!this.o.afterRelease,
      ),
    )
    return result
  }

  /** refuses a held message: it is never delivered, and its sender hears the human's reason */
  refuse(id: string, reason: string, by: string): HoldView {
    this.expire(this.o.now())
    const row = one<HoldRow>(this.o.sql, `SELECT * FROM judge_holds WHERE id = ? AND state = 'held'`, id)
    if (!row) throw this.notHeld(id)
    const verdict = JSON.parse(row.verdict) as StoredVerdict
    this.resolve(row, "refused", by)
    this.o.core.auditJudge("judge_override", row.from_ep, id, { ...this.storedDetail(row, verdict), by, action: "refuse", reason })
    this.tell(row, `relay: your message held for review as ${id} was refused by your human: ${reason}`)
    return this.view(this.row(id))
  }

  /** expires holds past their message TTL (body purged, sender told) and drops resolved ones past the audit window */
  sweep(): void {
    const now = this.o.now()
    this.expire(now)
    this.o.sql.all(`DELETE FROM judge_holds WHERE state IN ('released', 'refused', 'expired') AND resolved_at <= ?`, now - LIMITS.auditKeepS * 1000)
    this.o.sql.all(`DELETE FROM judge_sent WHERE created_at <= ?`, now - LIMITS.idempotencyS * 1000)
    for (const [key, times] of this.spent) if (!times.length || times[times.length - 1]! <= now - 3_600_000) this.spent.delete(key)
  }

  private expire(now: number): void {
    for (const row of this.o.sql.all<HoldRow>(`SELECT * FROM judge_holds WHERE state IN ('held', 'releasing') AND expires_at <= ?`, now)) {
      const verdict = JSON.parse(row.verdict) as StoredVerdict
      this.resolve(row, "expired", null)
      this.o.core.auditJudge("judge_expire", row.from_ep, row.id, this.storedDetail(row, verdict))
      const outcome = row.state === "releasing" && row.claim === null ? "with delivery unconfirmed" : "without review and was not delivered"
      this.tell(row, `relay: your message held for review as ${row.id} expired ${outcome}`)
      this.o.expired?.(row.id)
    }
  }

  /** the recipients by the boundary their message crosses; throws as send does for a target the sender cannot reach */
  private boundaries(policy: JudgePolicy, from: string, params: SendParams, origin: Origin): { groups: Map<string, string[]>; tree: string } {
    const subjects = () => this.o.core.judgeSubjects(from, params, origin)
    const { sender, recipients, tree } = this.o.within ? this.o.within(origin, subjects) : subjects()
    const groups = new Map<string, string[]>()
    for (const recipient of recipients) {
      const label = judgeBoundary(policy, sender, recipient)
      if (label !== null) groups.set(label, [...(groups.get(label) ?? []), recipient.address])
    }
    return { groups, tree }
  }

  private async judge(policy: JudgePolicy, from: string, body: string, groups: Map<string, string[]>): Promise<Verdict> {
    const verdicts = await Promise.all(
      [...groups].map(([boundary, to]) =>
        runJudge({
          body,
          side: "local",
          boundary,
          configVersion: this.version,
          client: this.client,
          cache: this.cache,
          timeoutMs: policy.timeout_s * 1000,
          failMode: policy.fail,
          ...(this.client && policy.model ? { model: policy.model.id } : {}),
          from: this.o.core.addressOf(from),
          to,
          now: this.o.now,
          stats: this.stats,
        }),
      ),
    )
    return mergeVerdicts(verdicts)
  }

  private shadow(policy: JudgePolicy, from: string, params: SendParams, origin: Origin, ref: string): void {
    const task = (async () => {
      try {
        const { groups, tree } = this.boundaries(policy, from, params, origin)
        if (!groups.size) return
        this.spend(policy, from, tree)
        const verdict = await this.judge(policy, from, params.body ?? "", groups)
        this.o.core.auditJudge("judge_shadow", from, ref, this.detail(verdict, params, groups))
      } catch (error) {
        this.o.log(`relay broker: a shadow judgement failed: ${error instanceof Error ? error.message : String(error)}`)
      }
    })()
    this.shadows.add(task)
    void task.finally(() => this.shadows.delete(task))
  }

  private hold(from: string, params: SendParams, origin: Origin, verdict: Verdict, groups: Map<string, string[]>, detail: JudgeAuditDetail): SendResult {
    const now = this.o.now()
    const id = newId("hold", now)
    // a hold never keeps a decision or choice: only decided hands them on, and the judge refuses those it would hold
    const { decision: _decision, choice: _choice, ...kept } = params
    const stored = { ...kept, client_id: params.client_id ?? id } as SendParams
    const to = [...groups.values()].flat()
    const record: StoredVerdict = { ...verdict, boundary: [...groups.keys()].join(" | "), to }
    const insert = () =>
      this.o.sql.all(
        `INSERT INTO judge_holds (id, from_ep, params, origin, verdict, created_at, expires_at, state) VALUES (?, ?, ?, ?, ?, ?, ?, 'held')`,
        id,
        from,
        JSON.stringify(stored),
        JSON.stringify(origin),
        JSON.stringify(record),
        now,
        now + (params.ttl_s ?? LIMITS.ttlDefaultS) * 1000,
      )
    if (origin.obj?.comment && this.o.holdAsk) this.o.holdAsk(id, origin.obj, insert)
    else insert()
    this.o.core.auditJudge("judge_hold", from, id, detail)
    return heldResult(id, params)
  }

  private detail(verdict: Verdict, params: SendParams, groups: Map<string, string[]>): JudgeAuditDetail {
    return {
      ...topicOf(params.to),
      side: "local",
      boundary: [...groups.keys()].join(" | "),
      prompt_version: verdict.prompt_version,
      categories: verdict.categories,
      sha256: sha256Hex(params.body ?? ""),
      verdict: verdict.verdict,
      source: verdict.source,
      reason: verdict.reason,
      to: [...groups.values()].flat(),
      ...(verdict.model ? { model: verdict.model } : {}),
      ...(verdict.ms !== undefined ? { ms: verdict.ms } : {}),
    }
  }

  private storedDetail(row: HoldRow, verdict: StoredVerdict): JudgeAuditDetail {
    const params = JSON.parse(row.params) as { to?: unknown; body?: string; sha256?: string }
    return {
      ...topicOf(params.to),
      side: "local",
      boundary: verdict.boundary,
      prompt_version: verdict.prompt_version,
      categories: verdict.categories,
      sha256: params.sha256 ?? sha256Hex(params.body ?? ""),
      verdict: verdict.verdict,
      to: verdict.to,
      ...(verdict.model ? { model: verdict.model } : {}),
    }
  }

  /** marks a hold resolved and purges its body and the judge's quotes of it */
  private resolve(row: HoldRow, state: "released" | "refused" | "expired", by: string | null): void {
    const { body, ...params } = JSON.parse(row.params) as SendParams
    const verdict = JSON.parse(row.verdict) as StoredVerdict
    const purged = { ...params, bytes: new TextEncoder().encode(body ?? "").length, sha256: sha256Hex(body ?? "") }
    const kinds = { ...verdict, redactions: verdict.redactions.map((r) => ({ kind: r.kind })) }
    const now = this.o.now()
    const updated = one(
      this.o.sql,
      `UPDATE judge_holds SET state = ?, by = ?, resolved_at = ?, params = ?, verdict = ?, claim = NULL
       WHERE id = ? AND state = ? AND claim IS ? AND (? != 'released' OR expires_at > ?) RETURNING id`,
      state,
      by,
      now,
      JSON.stringify(purged),
      JSON.stringify(kinds),
      row.id,
      row.state,
      row.claim,
      state,
      now,
    )
    if (!updated) throw new RelayError("not_found", `no held message ${row.id}`)
  }

  private tell({ from_ep: endpoint, id }: HoldRow, text: string, reportFailure = false): void {
    try {
      if (this.o.notice) this.o.notice(endpoint, text, id)
      else {
        this.o.core.judgeNotice(endpoint, text)
        this.o.wake(endpoint)
      }
    } catch (error) {
      if (reportFailure || !(error instanceof RelayError)) throw error
    }
  }

  private notHeld(id: string): RelayError {
    const row = one<{ expires_at: number }>(this.o.sql, "SELECT expires_at FROM judge_holds WHERE id = ? AND state = 'releasing'", id)
    return new RelayError("not_found", row ? `delivery of ${id} is unconfirmed (expires at ${iso(row.expires_at)})` : `no held message ${id}`)
  }

  private row(id: string): HoldRow {
    const row = one<HoldRow>(this.o.sql, `SELECT * FROM judge_holds WHERE id = ?`, id)
    if (!row) throw new RelayError("not_found", `no held message ${id}`)
    return row
  }

  private view(row: HoldRow): HoldView {
    const params = JSON.parse(row.params) as Partial<SendParams> & { bytes?: number }
    const verdict = JSON.parse(row.verdict) as StoredVerdict
    return {
      id: row.id,
      from: this.o.core.addressOf(row.from_ep),
      to: verdict.to,
      state: row.state,
      created_at: iso(row.created_at)!,
      expires_at: iso(row.expires_at)!,
      categories: verdict.categories,
      reason: verdict.reason,
      boundary: verdict.boundary,
      source: verdict.source,
      bytes: params.bytes ?? new TextEncoder().encode(params.body ?? "").length,
      by: row.by,
      resolved_at: iso(row.resolved_at),
    }
  }
}

/** what makes two sends under one client_id the same message, close to what core's idempotency compares */
const fingerprint = (p: SendParams, decided?: Decided): string =>
  sha256Hex(
    JSON.stringify([
      [p.to].flat().map(String).sort(),
      p.body,
      p.kind ?? "message",
      p.thread ?? null,
      p.reply_to ?? null,
      p.data_class ?? "public",
      (p.attachments ?? []).map((a) => a?.path).sort(),
      p.mime ?? null,
      p.ttl_s ?? LIMITS.ttlDefaultS,
      p.require_reply ?? null,
      ...decidedKey(decided),
    ]),
  )

function checkRetry(params: SendParams, before: string, decided?: Decided): void {
  if (before !== fingerprint(params, decided)) throw new RelayError("invalid_params", `client_id ${params.client_id} was already used for a different message`)
}

function heldResult(id: string, params: SendParams): SendResult {
  return { id, thread: params.thread ?? "", hop: 0, deliveries: [], held: { hold_id: id, side: "local" } }
}
