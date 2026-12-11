import { Database } from "bun:sqlite"
import { type ObjItemView, type ObjLimits, ObjectivesClient, RelayCore, type ScopeActor } from "@scp-dev/core"

export const HUMAN: ScopeActor = { kind: "human", tty: true }

class LimitedCore extends RelayCore {
  limits: Partial<ObjLimits> = {}
  protected override objLimits(): Partial<ObjLimits> {
    return this.limits
  }
}

/** an in-memory broker core with the reference objectives engine (with `limits` over its defaults), and typed clients that call it as a given actor */
export function objHome(limits: Partial<ObjLimits> = {}) {
  const db = new Database(":memory:")
  const core = new LimitedCore(
    { all: <T>(query: string, ...params: (string | number | null)[]) => db.query(query).all(...params) as T[] },
    { hash: (v) => v, transaction: (fn) => db.transaction(fn)() },
  )
  core.limits = limits
  core.migrate()
  const as = (actor: ScopeActor) => new ObjectivesClient(async (method, params) => core.objCall(actor, method, params))
  const human = as(HUMAN)
  return {
    core,
    as,
    human,
    /** every item of a space, archived ones too, with bodies */
    async items(space: string): Promise<(ObjItemView & { body: string })[]> {
      const { items } = await human.items({ space, include_archived: true, fields: ["body"], limit: Math.min(200, limits.objPageMax ?? 200) })
      return items as (ObjItemView & { body: string })[]
    },
    /** an item's link records */
    async links(item: string): Promise<{ id: string; url: string; kind: string; meta?: Record<string, unknown> }[]> {
      const { records } = await human.records("link", { item }, { limit: Math.min(200, limits.objPageMax ?? 200) })
      return records as unknown as { id: string; url: string; kind: string; meta?: Record<string, unknown> }[]
    },
  }
}
