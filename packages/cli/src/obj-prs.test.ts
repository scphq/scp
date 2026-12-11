import { describe, expect, test } from "bun:test"
import { ObjectivesClient } from "@scp-dev/core"
import { fleetHandback } from "./obj-fleet"
import { applyImport, planImport } from "./obj-import"
import { type GhPr, prMeta, prSignal, prSync } from "./obj-prs"
import { objHome } from "./testing/obj-home"

const base: GhPr = {
  number: 7,
  state: "OPEN",
  isDraft: false,
  reviewDecision: "REVIEW_REQUIRED",
  statusCheckRollup: [{ status: "COMPLETED", conclusion: "SUCCESS" }],
  comments: [],
  reviews: [],
  headRefOid: "abc1234",
  updatedAt: "2026-12-09T10:00:00Z",
}

describe("PR meta and signals", () => {
  test("gh's fields become the standard meta", () => {
    expect(prMeta(base)).toEqual({
      number: 7,
      state: "open",
      checks: "pass",
      review: "pending",
      sha: "abc1234",
      updated_at: "2026-12-09T10:00:00Z",
      comments: 0,
      reviews: 0,
    })
    expect(prMeta({ ...base, isDraft: true, statusCheckRollup: [{ status: "IN_PROGRESS", conclusion: null }] })).toMatchObject({
      state: "draft",
      checks: "pending",
    })
    expect(prMeta({ ...base, state: "MERGED", statusCheckRollup: [{ state: "FAILURE" }, { conclusion: "SUCCESS" }] })).toMatchObject({
      state: "merged",
      checks: "fail",
    })
    expect(prMeta({ state: "CLOSED", statusCheckRollup: null })).toEqual({ state: "closed", comments: 0, reviews: 0 })
  })

  test("a failed check, a new review and a new comment each signal; the first read and an unchanged PR do not", () => {
    const old = prMeta(base)
    expect(prSignal(undefined, old)).toBeUndefined()
    expect(prSignal(old, old)).toBeUndefined()
    expect(prSignal(old, prMeta({ ...base, statusCheckRollup: [{ conclusion: "FAILURE" }] }))).toBe("check_failed")
    expect(prSignal(old, prMeta({ ...base, reviews: [{}] }))).toBe("review")
    expect(prSignal(old, prMeta({ ...base, reviewDecision: "CHANGES_REQUESTED" }))).toBe("review")
    expect(prSignal(old, prMeta({ ...base, comments: [{}, {}] }))).toBe("comment")
  })

  test("a pass reads each PR link and puts only what changed, with its signal", async () => {
    const puts: Record<string, unknown>[] = []
    const ask = async (method: string, params: Record<string, unknown>) => {
      if (method === "obj_items")
        return {
          items: [
            { id: "obj_1", links_count: 2 },
            { id: "obj_2", links_count: 0 },
          ],
          cursor: null,
        }
      if (method === "obj_records")
        return {
          records: [
            { url: "https://github.com/a/b/pull/7", kind: "pr", meta: prMeta(base) },
            { url: "https://example.com/doc", kind: "doc" },
          ],
          cursor: null,
        }
      puts.push(params)
      return {}
    }
    const report = await prSync(
      new ObjectivesClient(ask),
      "local/scp",
      async () => ({ ...base, comments: [{}] }),
      () => "cid",
    )
    expect(report).toMatchObject({ checked: 1, written: 1, signals: [{ item: "obj_1", signal: "comment" }], failed: [] })
    expect(puts).toEqual([
      {
        type: "link",
        item: "obj_1",
        url: "https://github.com/a/b/pull/7",
        kind: "pr",
        meta: prMeta({ ...base, comments: [{}] }),
        signal: "comment",
        client_id: "cid",
      },
    ])
    const quiet = await prSync(
      new ObjectivesClient(ask),
      "local/scp",
      async () => base,
      () => "cid",
    )
    expect(quiet.written).toBe(0)
  })

  test("a put by a link's id also names its item, so a broker sends it to the item's home", async () => {
    const puts: Record<string, unknown>[] = []
    const ask = async (method: string, params: Record<string, unknown>) => {
      if (method === "obj_items") return { items: [{ id: "obj_1", links_count: 1 }], cursor: null }
      if (method === "obj_records") return { records: [{ id: "lnk_1", url: "https://github.com/a/b/pull/7", kind: "pr", meta: prMeta(base) }], cursor: null }
      puts.push(params)
      return {}
    }
    await prSync(
      new ObjectivesClient(ask),
      "acme/scp",
      async () => ({ ...base, comments: [{}] }),
      () => "cid",
    )
    expect(puts).toEqual([{ type: "link", id: "lnk_1", item: "obj_1", meta: prMeta({ ...base, comments: [{}] }), signal: "comment", client_id: "cid" }])
  })

  test("reads and puts an item's links by its address, so a broker with its own provider sends both to the item's home", async () => {
    const asked: [string, Record<string, unknown>][] = []
    const ask = async (method: string, params: Record<string, unknown>) => {
      asked.push([method, params])
      if (method === "obj_items") return { items: [{ id: "obj_1", address: "acme/scp/SCP-1", links_count: 1 }], cursor: null }
      if (method === "obj_records") return { records: [{ id: "lnk_1", url: "https://github.com/a/b/pull/7", kind: "pr", meta: prMeta(base) }], cursor: null }
      return {}
    }
    const report = await prSync(
      new ObjectivesClient(ask),
      "acme/scp",
      async () => ({ ...base, comments: [{}] }),
      () => "cid",
    )
    expect(report.signals).toEqual([{ item: "obj_1", url: "https://github.com/a/b/pull/7", signal: "comment" }])
    expect(asked.filter(([method]) => method !== "obj_items").map(([method, params]) => [method, params.item, params.id])).toEqual([
      ["obj_records", "acme/scp/SCP-1", undefined],
      ["obj_records", "acme/scp/SCP-1", undefined],
      ["obj_put", "acme/scp/SCP-1", "lnk_1"],
    ])
  })
})

describe("PR sync against the reference objectives engine", () => {
  test("updates a PR link by its id, keeping its title and the meta sync does not own", async () => {
    const home = objHome()
    await home.human.spaceCreate({ slug: "scp", key: "SCP" })
    const issue = await home.human.create({ space: "scp", kind: "issue", title: "fix it" })
    const url = "https://github.com/a/b/pull/7"
    await home.human.put("link", { item: issue.id, url, kind: "pr", title: "the fix", meta: { ...prMeta(base), imported: "ledger.md" } })
    let n = 0
    const report = await prSync(
      home.human,
      "scp",
      async () => ({ ...base, comments: [{}], state: "MERGED" }),
      () => `cid${++n}`,
    )
    expect(report).toMatchObject({ checked: 1, written: 1, failed: [] })
    const [link] = (await home.human.records("link", { item: issue.id }, { limit: 200 })).records as unknown as {
      title: string
      meta: Record<string, unknown>
    }[]
    expect(link!.title).toBe("the fix")
    expect(link!.meta).toEqual({ ...prMeta({ ...base, comments: [{}], state: "MERGED" }), imported: "ledger.md" })
  })

  test("keeps a meta field a member wrote while gh was answering", async () => {
    const home = objHome()
    await home.human.spaceCreate({ slug: "scp", key: "SCP" })
    const issue = await home.human.create({ space: "scp", kind: "issue", title: "fix it" })
    const url = "https://github.com/a/b/pull/7"
    const put = (await home.human.put("link", { item: issue.id, url, kind: "pr", meta: prMeta(base) })) as unknown as { id: string }
    let n = 0
    const report = await prSync(
      home.human,
      "scp",
      async () => {
        await home.human.put("link", { id: put.id, meta: { ...prMeta(base), note: "waiting on design" } })
        return { ...base, comments: [{}] }
      },
      () => `cid${++n}`,
    )
    expect(report).toMatchObject({ checked: 1, written: 1, failed: [] })
    const [link] = (await home.human.records("link", { item: issue.id }, { limit: 200 })).records as unknown as { meta: Record<string, unknown> }[]
    expect(link!.meta).toEqual({ ...prMeta({ ...base, comments: [{}] }), note: "waiting on design" })
  })

  test("pages within a home's lower objPageMax", async () => {
    const home = objHome({ objPageMax: 50 })
    await home.human.spaceCreate({ slug: "scp", key: "SCP" })
    const issue = await home.human.create({ space: "scp", kind: "issue", title: "fix it" })
    await home.human.put("link", { item: issue.id, url: "https://github.com/a/b/pull/7", kind: "pr", meta: prMeta(base) })
    let n = 0
    const report = await prSync(
      home.human,
      "scp",
      async () => ({ ...base, comments: [{}] }),
      () => `cid${++n}`,
      50,
    )
    expect(report).toMatchObject({ checked: 1, written: 1, failed: [] })
  })
})

describe("paging through a broker", () => {
  test("imports, PR sync and hand-backs given no page size leave limit out and follow the cursor, so a forwarded listing fits any hub", async () => {
    const asked: [string, Record<string, unknown>][] = []
    const link = { id: "lnk_1", url: "https://github.com/a/b/pull/7", kind: "pr", meta: prMeta(base) }
    const ask = async (method: string, params: Record<string, unknown>) => {
      asked.push([method, params])
      if (method === "obj_spaces") return { spaces: [{ labels: [] }] }
      if (method === "obj_items") return { items: params.cursor ? [] : [{ id: "obj_1", links_count: 1 }], cursor: params.cursor ? null : "next" }
      if (method === "obj_records") return { records: params.cursor ? [] : [link], cursor: params.cursor ? null : "next" }
      if (method === "obj_get") return { id: "obj_1", kind: "issue" }
      return { results: [{ id: "obj_new" }] }
    }
    const obj = new ObjectivesClient(ask)
    const ledger = { text: "## Topic\n- 💡 **Linked** (2026-12-01) see https://github.com/a/b/pull/7", source: "ledger.md" }
    await applyImport(planImport(ledger, undefined, { space: "acme/k", rosterSpace: "acme/scp", repos: {} }), obj, () => "cid")
    await prSync(
      obj,
      "acme/scp",
      async () => ({ ...base, comments: [{}] }),
      () => "cid",
    )
    const exited = { endpoint: { id: "ep_w", address: "acme/laptop/w", objective: { item: "obj_1" } } }
    await fleetHandback(obj, exited, 0, "opened https://github.com/a/b/pull/9", () => "cid")
    const listings = asked.filter(([method]) => method === "obj_items" || method === "obj_records")
    expect(listings.length).toBeGreaterThanOrEqual(6)
    expect(listings.filter(([, params]) => "limit" in params)).toEqual([])
    expect(listings.filter(([, params]) => params.cursor === "next").length).toBeGreaterThanOrEqual(3)
  })
})
