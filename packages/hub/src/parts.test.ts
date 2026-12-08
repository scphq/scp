import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import type { RelayError, SqlValue } from "@scp-dev/core"
import { FederatedCore } from "./federation"
import { endpointParts, PART_VIEWS, referencedFirst, renameGroup, SyncTracker } from "./parts"

const agent = (handle: string, extra: object = {}) => ({ address: `local/${handle}`, kind: "agent", parent_ep: null, ...extra })

describe("endpoint parts", () => {
  test("a list past one part names, in each part, only rows of that part or an earlier one", () => {
    const views = [
      ...Array.from({ length: PART_VIEWS }, (_, i) => agent(`c${i}`, { parent_ep: `p${i % 7}` })),
      agent("g", { caps: { caps: [{ id: "x", dir: "out", by: "ep:c3", sels: [{ sel: "*", via: "ep:p1" }] }], allow: { k: [{ sel: "*", via: "ep:p6" }] } } }),
      ...Array.from({ length: 7 }, (_, i) => agent(`p${i}`)),
    ]
    const parts = endpointParts(views)
    expect(parts.length).toBe(2)
    const seen = new Set<string>()
    for (const part of parts) {
      for (const view of part) seen.add(view.address.replace(/^[a-z]+\//, ""))
      for (const view of part) {
        if (typeof view.parent_ep === "string") expect(seen.has(view.parent_ep)).toBe(true)
      }
    }
    const order = parts.flat().map((view) => view.address)
    expect(order.indexOf("local/c3")).toBeLessThan(order.indexOf("local/g"))
    expect(order.indexOf("local/p6")).toBeLessThan(order.indexOf("local/g"))
    expect(parts.flat()).toHaveLength(views.length)
  })

  test("a list of one part keeps its order, and a cycle still places every view once", () => {
    const small = [agent("b", { parent_ep: "a" }), agent("a")]
    expect(endpointParts(small)).toEqual([small])
    const cycle = [agent("a", { parent_ep: "b" }), agent("b", { parent_ep: "a" }), agent("c")]
    expect(
      referencedFirst(cycle)
        .map((view) => view.address)
        .sort(),
    ).toEqual(["local/a", "local/b", "local/c"])
  })

  test("a sync tracker sweeps only on the last part in order, and a refused part leaves the sync as it was", () => {
    const syncs = new SyncTracker()
    const first = syncs.take("m", { id: "s", part: 1, parts: 2 })
    expect([first.intact, first.closing]).toEqual([true, false])
    first.commit()
    const refused = syncs.take("m", { id: "s", part: 2, parts: 2 })
    expect([refused.intact, refused.closing]).toEqual([true, true])
    const again = syncs.take("m", { id: "s", part: 2, parts: 2 })
    expect(again.closing).toBe(true)
    again.commit()
    const late = syncs.take("m", { id: "s", part: 2, parts: 2 })
    expect(late.intact).toBe(false)
  })

  test("a delta's renames go together with the rows they name, parents first, and the rest after", () => {
    const views = [
      agent("x"),
      agent("b", { was: "a", parent_ep: "p" }),
      agent("a", { was: "b" }),
      agent("p", { parent_ep: "q" }),
      agent("q"),
      agent("y", { parent_ep: "b" }),
    ]
    const { together, rest } = renameGroup(views)
    expect(together.map((view) => view.address)).toEqual(["local/q", "local/p", "local/b", "local/a"])
    expect(rest.map((view) => view.address)).toEqual(["local/x", "local/y"])
  })

  test("the sync limit holds for a mirror with no open sync, as an out of order part applies", () => {
    const db = new Database(":memory:")
    const core = new FederatedCore(
      { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] },
      {
        hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
        transaction: (fn) => db.transaction(fn)(),
      },
    )
    core.migrate()
    const refused = (() => {
      try {
        core.mirror("desk", [agent("a"), agent("b"), agent("c")], { syncEndpoints: 2 })
      } catch (error) {
        return error as RelayError
      }
    })()
    expect(refused?.message).toBe("mirror sync has too many endpoints")
    expect(core.remoteViews({ machine: "desk" })).toEqual([])
  })
})
