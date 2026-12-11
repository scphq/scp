import { describe, expect, test } from "bun:test"
import { ObjectivesClient } from "@scp-dev/core"
import { RelayUsage } from "./common"
import { objHome } from "./testing/obj-home"
import { cutBytes, fleetHandback, handbackBlocked, handbackLinks, handbackOps, spawnObjective } from "./obj-fleet"

describe("spawnObjective", () => {
  test("a worker becomes an issue under its spawner's item, with the prompt as its brief", () => {
    expect(spawnObjective({}, "fix the parser", "issue", {})).toEqual({ kind: "issue", brief: "fix the parser" })
    expect(spawnObjective({}, undefined, "project", {})).toEqual({ kind: "project" })
    expect(spawnObjective({ obj: "SCP-4" }, "p", "issue", {})).toEqual({ item: "SCP-4", kind: "issue", brief: "p" })
    expect(spawnObjective({ obj: "SCP-4", "obj-kind": "assign" }, "p", "issue", {})).toEqual({ item: "SCP-4" })
  })

  test("--no-obj maps nothing, SCP_OBJECTIVES_FLEET=0 sends nothing, bad flags are usage errors", () => {
    expect(spawnObjective({ "no-obj": true }, "p", "issue", {})).toBe(false)
    expect(spawnObjective({}, "p", "issue", { SCP_OBJECTIVES_FLEET: "0" })).toBeUndefined()
    expect(() => spawnObjective({ "no-obj": true, obj: "SCP-1" }, undefined, "issue", {})).toThrow(RelayUsage)
    expect(() => spawnObjective({ "obj-kind": "assign" }, undefined, "issue", {})).toThrow("--obj-kind assign needs --obj <item>")
    expect(() => spawnObjective({ "obj-kind": "epic" }, undefined, "issue", {})).toThrow(RelayUsage)
  })

  test("a long brief is cut on a character boundary", () => {
    const cut = cutBytes("é".repeat(10), 5)
    expect(cut).toBe("éé")
    expect(cutBytes("é".repeat(10), 5, true)).toBe("éé")
  })
})

describe("hand-backs", () => {
  const worker = { id: "ep_w", address: "local/worker" }

  test("exit 0 moves an issue to in_review with the output as a comment and its PRs as links, then releases the worker", () => {
    const ops = handbackOps({ id: "obj_1", kind: "issue", state_category: "started" }, worker, 0, "opened https://github.com/a/b/pull/7")
    expect(ops).toEqual([
      {
        method: "obj_put",
        params: { type: "comment", kind: "handback", item: "obj_1", body: "local/worker handed back (exit 0)\n\nopened https://github.com/a/b/pull/7" },
      },
      { method: "obj_put", params: { type: "link", item: "obj_1", url: "https://github.com/a/b/pull/7", kind: "pr" } },
      { method: "obj_update", params: { item: "obj_1", set: { state: "in_review" } } },
      { method: "obj_release", params: { agent: "ep_w", to: "parent" } },
    ])
  })

  test("a failed exit or a last line saying blocked moves it to blocked; a closed item keeps its state", () => {
    expect(handbackBlocked(2, "")).toBe(true)
    expect(handbackBlocked(0, "work\nBlocked: no token\n")).toBe(true)
    expect(handbackBlocked(0, "blockedness")).toBe(false)
    const done = handbackOps({ id: "obj_1", kind: "issue", state_category: "completed" }, worker, 1, "")
    expect(done.map((op) => op.method)).toEqual(["obj_put", "obj_release"])
  })

  test("a project lane gets a status update instead of a state", () => {
    const ops = handbackOps({ id: "obj_2", kind: "project" }, worker, 1, "")
    expect(ops.slice(1, 3)).toEqual([
      { method: "obj_update", params: { item: "obj_2", set: { status: "paused" } } },
      { method: "obj_put", params: { type: "update", item: "obj_2", health: "at_risk", body: "exit 1" } },
    ])
  })

  test("links are GitHub PRs, commits and releases, each once", () => {
    expect(handbackLinks("see https://github.com/a/b/pull/1, https://github.com/a/b/pull/1 and https://github.com/a/b/issues/2")).toEqual([
      "https://github.com/a/b/pull/1",
    ])
  })

  test("fleetHandback reads the worker's item and writes one batch, and does nothing for a worker without one", async () => {
    const asked: [string, Record<string, unknown>][] = []
    const ask = async (method: string, params: Record<string, unknown>) => {
      asked.push([method, params])
      return method === "obj_get" ? { id: "obj_1", kind: "issue" } : {}
    }
    const exited = { endpoint: { id: "ep_w", address: "local/worker", objective: { item: "obj_1", short_id: "SCP-1" } } }
    expect(await fleetHandback(new ObjectivesClient(ask), exited, 0, "ok", () => "cid")).toBe("obj_1")
    expect(asked.map(([method]) => method)).toEqual(["obj_get", "obj_batch"])
    expect(asked[1]![1].client_id).toBe("cid")
    expect(await fleetHandback(new ObjectivesClient(ask), { endpoint: { id: "ep_x", objective: null } }, 0, "", () => "cid")).toBeUndefined()
    expect(asked).toHaveLength(2)
  })
})

describe("the fleet mapping against the reference objectives engine", () => {
  test("a spawn maps an item, a hand-back comments, moves it and gives it back; a held worker's later run still finds it", async () => {
    const home = objHome()
    const lead = home.core.claim({ handle: "lead", harness: "codex" }).endpoint.id
    await home.human.spaceCreate({ slug: "scp", key: "SCP" })
    await home.human.spaceMember({ space: "scp", principal: "local/lead", role: "member", tree: true })
    const lane = await home.human.create({ space: "scp", kind: "project", title: "lane", agent: "local/lead" })
    const spawner = { kind: "endpoint", id: lead, auth: "session" } as const
    const { token } = home.core.grant(spawner, { name: "w", objective: { item: lane.id, kind: "issue", brief: "fix it" } })
    const worker = home.core.claim({ handle: "w", harness: "codex", grant: token } as never).endpoint
    expect(worker.objective?.item).toBeString()
    const obj = home.as(spawner)
    const exited = { endpoint: { id: worker.id, address: worker.address, objective: worker.objective ?? null } }
    const item = worker.objective!.item
    expect(await fleetHandback(obj, exited, 0, "opened https://github.com/a/b/pull/9", () => "c1")).toBe(item)
    const view = (await home.human.get(item, ["comments", "links"])) as unknown as {
      state: string
      agent: string | null
      last_agent: string | null
      comments: { records: { kind: string; body: string }[] }
      links: { records: { url: string; kind: string }[] }
    }
    expect(view).toMatchObject({ state: "in_review", last_agent: worker.id })
    expect(view.agent).not.toBe(worker.id)
    expect(view.comments.records.map(({ kind, body }) => ({ kind, body }))).toEqual([
      { kind: "handback", body: "local/w handed back (exit 0)\n\nopened https://github.com/a/b/pull/9" },
    ])
    expect(view.links.records.map(({ url, kind }) => ({ url, kind }))).toEqual([{ url: "https://github.com/a/b/pull/9", kind: "pr" }])
    const later = { endpoint: { id: worker.id, address: worker.address, objective: null } }
    expect(await fleetHandback(obj, later, 1, "BLOCKED: no token", () => "c2")).toBeUndefined()
    expect(await fleetHandback(obj, later, 1, "BLOCKED: no token", () => "c2", item)).toBe(item)
    const after = (await home.human.get(item, ["comments"])) as unknown as { state: string; comments: { records: unknown[] } }
    expect(after.state).toBe("blocked")
    expect(after.comments.records).toHaveLength(2)
  })
})

describe("links a hand-back names again", () => {
  test("keep the title and meta the item's link already has", async () => {
    const home = objHome()
    await home.human.spaceCreate({ slug: "scp", key: "SCP" })
    const issue = await home.human.create({ space: "scp", kind: "issue", title: "fix it" })
    const url = "https://github.com/a/b/pull/9"
    await home.human.put("link", { item: issue.id, url, kind: "pr", title: "the fix", meta: { imported: "ledger.md", number: 9 } })
    const worker = home.core.claim({ handle: "w", harness: "codex" }).endpoint
    const exited = { endpoint: { id: worker.id, address: worker.address, objective: { item: issue.id } } }
    expect(await fleetHandback(home.human, exited, 0, `opened ${url} and https://github.com/a/b/pull/10`, () => "c1")).toBe(issue.id)
    const links = (await home.human.records("link", { item: issue.id }, { limit: 200 })).records as unknown as {
      url: string
      title: string
      meta: Record<string, unknown>
    }[]
    expect(links.find((link) => link.url === url)).toMatchObject({ title: "the fix", meta: { imported: "ledger.md", number: 9 } })
    expect(links.map((link) => link.url).sort()).toEqual(["https://github.com/a/b/pull/10", url])
  })

  test("are read in pages within a home's lower objPageMax", async () => {
    const home = objHome({ objPageMax: 50 })
    await home.human.spaceCreate({ slug: "scp", key: "SCP" })
    const issue = await home.human.create({ space: "scp", kind: "issue", title: "fix it" })
    const worker = home.core.claim({ handle: "w", harness: "codex" }).endpoint
    const exited = { endpoint: { id: worker.id, address: worker.address, objective: { item: issue.id } } }
    expect(await fleetHandback(home.human, exited, 0, "opened https://github.com/a/b/pull/10", () => "c1", undefined, 50)).toBe(issue.id)
    expect((await home.human.get(issue.id)).state).toBe("in_review")
  })
})
