import { describe, expect, test } from "bun:test"
import { ObjectivesClient } from "@scp-dev/core"
import { type GhPr, prMeta, prSignal, prSync } from "./obj-prs"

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
})
