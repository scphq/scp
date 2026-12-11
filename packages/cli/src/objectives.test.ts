import { describe, expect, test } from "bun:test"
import { objPageMax, RelayUsage } from "./common"
import { linkKind, ObjectivesClient, objEventLine, objLines } from "@scp-dev/core"
import { objCall, objReadsStdin, resolveObjCall } from "./objectives"

const id = () => "cid"

describe("the objectives page size", () => {
  test("is the objPageMax hello reported, at most 200, and 200 when it reported none", () => {
    expect(objPageMax({ objPageMax: 50 })).toBe(50)
    expect(objPageMax({ objPageMax: 1000 })).toBe(200)
    expect(objPageMax({ objPageMax: null })).toBe(200)
    expect(objPageMax(undefined)).toBe(200)
  })
})

describe("objCall", () => {
  test("obj new carries the fields as the contract names them", () => {
    const call = objCall(
      "obj",
      { space: "local/scp", prio: "high", label: "bug,cli", due: "2026-12-24", estimate: "3", owner: "me", state: "todo" },
      ["new", "fix the parser"],
      id,
    )
    expect(call).toEqual({
      method: "obj_create",
      params: {
        space: "local/scp",
        state: "todo",
        priority: 2,
        estimate: 3,
        due: "2026-12-24",
        owner: "me",
        labels: ["bug", "cli"],
        kind: "issue",
        title: "fix the parser",
        client_id: "cid",
      },
    })
  })

  test("obj new needs a space or a parent, and an initiative takes no parent", () => {
    expect(() => objCall("obj", {}, ["new", "x"], id)).toThrow(RelayUsage)
    expect(() => objCall("obj", { parent: "SCP-1", kind: "initiative" }, ["new", "x"], id)).toThrow(RelayUsage)
    expect(objCall("obj", { parent: "SCP-1" }, ["new", "x"], id).params).toMatchObject({ parent: "SCP-1", kind: "issue" })
  })

  test("ls passes the query text as a filter for the server to parse", () => {
    expect(objCall("obj", { view: "my", limit: "20" }, ["ls", "state:todo,in_progress", "agent:me"], id)).toEqual({
      method: "obj_items",
      params: { view: "my", filter: "state:todo,in_progress agent:me", limit: 20 },
    })
    expect(objCall("obj", {}, [], id)).toEqual({ method: "obj_items", params: {} })
  })

  test("set, mv and close", () => {
    expect(objCall("obj", { prio: "none", agent: "none", "if-version": "4" }, ["set", "SCP-9"], id)).toEqual({
      method: "obj_update",
      params: { item: "SCP-9", set: { priority: 0, agent: null }, if_version: 4, client_id: "cid" },
    })
    expect(() => objCall("obj", {}, ["set", "SCP-9"], id)).toThrow(RelayUsage)
    expect(objCall("obj", {}, ["mv", "SCP-9", "in_review"], id).params).toEqual({ item: "SCP-9", set: { state: "in_review" }, client_id: "cid" })
    expect(objCall("obj", { canceled: true, comment: "dup" }, ["close", "SCP-9"], id)).toEqual({
      method: "obj_batch",
      params: {
        ops: [
          { method: "obj_put", params: { type: "comment", item: "SCP-9", body: "dup" } },
          { method: "obj_update", params: { item: "SCP-9", set: { state: "canceled" } } },
        ],
        client_id: "cid",
      },
      close: "canceled",
    })
  })

  test("claim, comment, update and inbox", () => {
    expect(objCall("obj", { release: true }, ["claim", "SCP-9"], id).params).toEqual({ item: "SCP-9", release: true, client_id: "cid" })
    expect(() => objCall("obj", { release: true, steal: true }, ["claim", "SCP-9"], id)).toThrow(RelayUsage)
    expect(objCall("obj", { links: true }, ["show", "SCP-9"], id).params).toEqual({ item: "SCP-9", include: ["links", "relations"] })
    expect(objCall("obj", {}, ["comment", "SCP-9", "done in #12"], id).params).toEqual({
      type: "comment",
      item: "SCP-9",
      body: "done in #12",
      client_id: "cid",
    })
    expect(objCall("obj", { health: "at_risk" }, ["update", "SCP-2", "slipping"], id).params).toEqual({
      type: "update",
      item: "SCP-2",
      health: "at_risk",
      body: "slipping",
      client_id: "cid",
    })
    expect(() => objCall("obj", { health: "fine" }, ["update", "SCP-2", "x"], id)).toThrow(RelayUsage)
    expect(objCall("obj", { "read-all": true }, ["inbox"], id).params).toEqual({ all: true, read: true, client_id: "cid" })
    expect(objCall("obj", { unread: true }, ["inbox"], id)).toEqual({ method: "obj_inbox", params: { unread: true } })
  })

  test("links infer their kind, relations name theirs, unlink takes a record id", () => {
    expect(objCall("obj", {}, ["link", "SCP-9", "https://github.com/a/b/pull/7"], id).params).toEqual({
      type: "link",
      item: "SCP-9",
      url: "https://github.com/a/b/pull/7",
      kind: "pr",
      client_id: "cid",
    })
    expect(objCall("obj", { blocks: "SCP-10" }, ["link", "SCP-9"], id).params).toEqual({
      type: "relation",
      item: "SCP-9",
      relation: "blocks",
      to: "SCP-10",
      client_id: "cid",
    })
    expect(() => objCall("obj", {}, ["link", "SCP-9", "ftp://x"], id)).toThrow(RelayUsage)
    expect(objCall("obj", {}, ["unlink", "lnk_abc"], id).params).toEqual({ type: "link", id: "lnk_abc", client_id: "cid" })
    expect(() => objCall("obj", {}, ["unlink", "SCP-1"], id)).toThrow(RelayUsage)
    expect(linkKind("https://github.com/a/b/commit/abc1234")).toBe("commit")
    expect(linkKind("https://github.com/a/b/releases/tag/v1.0.0")).toBe("release")
    expect(linkKind("https://example.com")).toBe("other")
  })

  test("watch streams a space or one item; sub keeps a subscription", () => {
    expect(objCall("obj", {}, ["watch"], id)).toEqual({ method: "obj_watch", params: {} })
    expect(objCall("obj", {}, ["watch", "local/scp"], id)).toEqual({ method: "obj_watch", params: { spaces: ["local/scp"] } })
    expect(objCall("obj", {}, ["watch", "SCP-3"], id)).toEqual({ method: "obj_watch", params: {}, item: "SCP-3" })
    expect(objCall("obj", { off: true }, ["sub", "SCP-3"], id).params).toEqual({ item: "SCP-3", on: false, client_id: "cid" })
  })

  test("flags another action takes are refused", () => {
    expect(() => objCall("obj", { health: "on_track" }, ["new", "x"], id)).toThrow("obj new does not take --health")
    expect(() => objCall("obj", {}, ["frobnicate"], id)).toThrow(RelayUsage)
  })

  test("space, initiative and cycle", () => {
    expect(objCall("space", { access: "org_read" }, ["new", "scp", "SCP"], id).params).toEqual({
      slug: "scp",
      key: "SCP",
      access: "org_read",
      client_id: "cid",
    })
    expect(() => objCall("space", {}, ["new", "SCP", "SCP"], id)).toThrow(RelayUsage)
    expect(() => objCall("space", {}, ["new", "scp", "scp"], id)).toThrow(RelayUsage)
    expect(objCall("space", { role: "guest" }, ["member", "local/scp", "local/worker"], id).params).toEqual({
      space: "local/scp",
      principal: "local/worker",
      role: "guest",
      client_id: "cid",
    })
    expect(objCall("initiative", { space: "local/scp", target: "2027-01-31" }, ["new", "Rust port"], id).params).toEqual({
      space: "local/scp",
      target_on: "2027-01-31",
      kind: "initiative",
      title: "Rust port",
      client_id: "cid",
    })
    expect(objCall("initiative", {}, ["link", "SCP-1", "SCP-4"], id)).toEqual({
      method: "obj_update",
      params: { item: "SCP-4", set: {}, client_id: "cid" },
      merge: { field: "initiatives", id: "SCP-1", remove: false },
    })
    expect(objCall("initiative", {}, ["ls", "status:in_progress"], id).params).toEqual({ filter: "kind:initiative status:in_progress" })
    expect(objCall("cycle", {}, ["new", "local/scp", "2026-12-14", "2026-12-27"], id).params).toEqual({
      type: "cycle",
      space: "local/scp",
      starts_on: "2026-12-14",
      ends_on: "2026-12-27",
      client_id: "cid",
    })
    expect(objCall("cycle", {}, ["add", "SCP-9", "none"], id).params).toEqual({ item: "SCP-9", set: { cycle: null }, client_id: "cid" })
  })
})

describe("stdin and reads before a call", () => {
  test("comment and update without text read it from stdin", () => {
    expect(objReadsStdin("obj", ["comment", "SCP-1"])).toBe(true)
    expect(objReadsStdin("obj", ["update", "SCP-1", "-"])).toBe(true)
    expect(objReadsStdin("obj", ["comment", "SCP-1", "text"])).toBe(false)
    expect(objReadsStdin("space", ["comment", "SCP-1"])).toBe(false)
  })

  test("closing a project sets its status, closing an issue its state", async () => {
    const call = objCall("obj", {}, ["close", "SCP-2"], id)
    await resolveObjCall(call, new ObjectivesClient(async () => ({ kind: "project" })))
    expect(call.params.set).toEqual({ status: "completed" })
    const issue = objCall("obj", { canceled: true }, ["close", "SCP-3"], id)
    await resolveObjCall(issue, new ObjectivesClient(async () => ({ kind: "issue" })))
    expect(issue.params.set).toEqual({ state: "canceled" })
  })

  test("an initiative link removes the initiative by its id, whatever name the caller gave", async () => {
    const call = objCall("initiative", { rm: true }, ["link", "SCP-1", "SCP-4"], id)
    const answers = [{ initiatives: ["obj_i", "obj_x"], version: 5 }, { id: "obj_i" }]
    await resolveObjCall(call, new ObjectivesClient(async () => answers.shift()))
    expect(call.params).toEqual({ item: "SCP-4", set: { initiatives: ["obj_x"] }, if_version: 5, client_id: "cid" })
  })

  test("a cycle alias becomes the cycle's id, and a missing one is a usage error", async () => {
    const call = objCall("cycle", {}, ["add", "SCP-9", "current"], id)
    const answers: unknown[] = [{ space: "local/scp" }, { records: [{ id: "cyc_2", status: "current" }] }]
    await resolveObjCall(call, new ObjectivesClient(async () => answers.shift()))
    expect(call.params.set).toEqual({ cycle: "cyc_2" })
    const missing = objCall("obj", { space: "local/scp", cycle: "next" }, ["new", "x"], id)
    await expect(resolveObjCall(missing, new ObjectivesClient(async () => ({ records: [] })))).rejects.toThrow("local/scp has no next cycle")
  })
})

describe("objLines", () => {
  test("rows show short id, progress, priority, title and agent", () => {
    const lines = objLines("obj_items", {
      items: [{ short_id: "SCP-1", kind: "issue", state: "todo", priority: 2, title: "a", agent: "ep_1" }],
      cursor: "c1",
      principals: { ep_1: { address: "local/worker" } },
    })
    expect(lines).toEqual(["SCP-1  todo  high  a  @local/worker", "more: --cursor c1"])
    expect(objLines("obj_items", { items: [] })).toEqual(["no items"])
  })

  test("a live event", () => {
    expect(objEventLine({ space: "local/scp", event: { at: "t", type: "state", summary: "todo -> done" }, item: { short_id: "SCP-1" } })).toBe(
      "t  SCP-1  state  todo -> done",
    )
  })
})
