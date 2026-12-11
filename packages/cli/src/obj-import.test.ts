import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { join } from "node:path"
import type { ObjItemView } from "@scp-dev/core"
import { AMBIGUOUS, applyImport, parseLedger, parseRoster, planImport, splitImportBody, TWO_KEYS } from "./obj-import"
import { objHome } from "./testing/obj-home"

const fixtures = join(import.meta.dir, "testing", "fixtures")
const ledger = { text: readFileSync(join(fixtures, "ledger.md"), "utf8"), source: "ledger.md" }
const roster = { text: readFileSync(join(fixtures, "roster.md"), "utf8"), source: "roster.md" }
const opts = { space: "local/platform", rosterSpace: "local/scp", repos: { platform: "example/platform", scp: "example/scp" } }

describe("parsing the ledger", () => {
  test("status glyphs map to states and labels; log lines are skipped", () => {
    const { entries, skipped, topics } = parseLedger(ledger.text, opts.repos)
    const by = (title: string) => entries.find((entry) => entry.title === title)!
    expect(by("SDKs shipped")).toMatchObject({ state: "done", kind: "issue", date: "2026-10-27" })
    expect(by("Remote containers, tunneled back").state).toBe("triage")
    expect(by("Cloud-only fleet switch")).toMatchObject({ state: "triage", labels: ["owner-direction"], kind: "project", lane: "switch-cloud-v1" })
    expect(by("Cross-region spreading")).toMatchObject({ state: "in_progress", kind: "project" })
    expect(by("Burst boxes destroyed while busy").labels).toEqual(["bug"])
    expect(by("Second provider").state).toBe("blocked")
    expect(by("Re-home the shared image")).toMatchObject({ state: "blocked", labels: ["waiting-on-owner"] })
    expect(by("Fourth node").state).toBe("done")
    expect(by("Phase-out of the old box").links).toEqual(["https://github.com/example/platform/pull/1042"])
    expect(by("Keys page").links).toEqual([
      "https://github.com/example/platform/commit/abcdef0123456789",
      "https://github.com/example/platform/releases/tag/v1.2.0",
    ])
    expect(by("Remote containers, tunneled back").text).toContain('"what if people could run their containers on our machines?"')
    expect(by("Remote containers, tunneled back").text).toContain("Open questions: volumes, port forwarding.")
    expect(skipped).toBe(5)
    expect(topics.map((topic) => topic.title)).toEqual(["Autoscaler / fleet scale-out", "Dashboard / product", "1) Revenue tracking"])
  })

  test("roster rows become projects with their status", () => {
    const { rows, notes } = parseRoster(roster.text)
    expect(rows.map((row) => [row.lane, row.progress.status, row.health])).toEqual([
      ["core", "completed", null],
      ["broker1", "completed", null],
      ["store", "paused", null],
      ["store", "completed", null],
      ["handoff", "paused", "off_track"],
      ["stall", "in_progress", null],
      ["bench", "completed", null],
    ])
    expect(notes).toEqual(["Merge rule: conventional titles; changesets for the crates."])
  })
})

describe("applying an import", () => {
  test("creates everything once, a second run changes nothing, and a person's edit is a conflict, never overwritten", async () => {
    const home = objHome()
    const obj = home.human
    let n = 0
    const id = () => `c${++n}`
    const find = async (space: string, pick: (row: ObjItemView & { body: string }) => boolean) => (await home.items(space)).find(pick)!
    const urls = async (item: string) => (await home.links(item)).map((link) => link.url)
    const plan = planImport(ledger, roster, opts)
    const first = await applyImport(plan, obj, id)
    expect(first.failed).toEqual([])
    expect(first.created).toHaveLength(plan.items.length)
    const { spaces } = await obj.spaces()
    expect(spaces.map((space) => space.address).sort()).toEqual(["local/platform", "local/scp"])
    const platform = (await obj.spaces({ space: "local/platform" })).spaces[0]!
    expect(platform.labels.map((label) => label.name).sort()).toEqual(["bug", "owner-direction", "waiting-on-owner"])
    const shipped = await find("local/platform", (row) => row.title === "SDKs shipped")
    expect(shipped).toMatchObject({ kind: "issue", state: "done", created_at: "2026-10-27T00:00:00.000Z" })
    expect(splitImportBody(shipped.body).text).toStartWith("✅ **SDKs shipped** (2026-10-27)")
    const lane = await find("local/scp", (row) => row.ext_key === "roster:core")
    expect(lane).toMatchObject({ kind: "project", status: "completed" })
    expect(await urls(lane.id)).toEqual(["https://github.com/example/scp/pull/202", "scp:branch/feat/core-crate"])
    const handoff = await find("local/scp", (row) => row.ext_key === "roster:handoff")
    expect(handoff.health).toBe("off_track")

    const second = await applyImport(planImport(ledger, roster, opts), obj, id)
    expect(second).toMatchObject({ created: [], updated: [], conflicts: [], failed: [] })
    expect(second.unchanged).toHaveLength(plan.items.length)

    await obj.update(shipped.id, { title: "SDKs shipped, renamed by a person" })
    const edited = { ...ledger, text: ledger.text.replace("the TypeScript and Python SDKs are out", "both SDKs are out") }
    const third = await applyImport(planImport(edited, roster, opts), obj, id)
    expect(third.conflicts.map((row) => row.item)).toEqual([shipped.id])
    expect((await obj.get(shipped.id)).title).toBe("SDKs shipped, renamed by a person")

    const page = await find("local/platform", (row) => row.title === "Revenue page")
    const moved = { ...ledger, text: ledger.text.replace("💡 **Revenue page**", "🛠 **Revenue page**") }
    const fourth = await applyImport(planImport(moved, roster, opts), obj, id)
    expect(fourth.updated).toEqual([page.ext_key as string])
    expect((await obj.get(page.id)).state).toBe("in_progress")

    const keys = await find("local/platform", (row) => row.title === "Keys page")
    const relinked = await applyImport(planImport(moved, roster, { ...opts, repos: { ...opts.repos, "": "x/y" } }), obj, id)
    expect(relinked.updated).toEqual([])
    const linked = await applyImport(planImport({ ...moved, text: moved.text.replace("#726 merged", "platform #726 merged") }, roster, opts), obj, id)
    expect(linked.updated).toEqual([keys.ext_key as string])
    expect(await urls(keys.id)).toContain("https://github.com/example/platform/pull/726")
    const store = await find("local/scp", (row) => row.ext_key === "roster:store")
    const prs = await applyImport(planImport(moved, roster, { ...opts, repos: { platform: "example/platform", scp: "example/scp2" } }), obj, id)
    expect(prs.updated).toContain("roster:core")
    expect((await obj.get(store.id)).title).toBe("store: experimental storage backend")
    expect(await urls(lane.id)).toEqual(["scp:branch/feat/core-crate", "https://github.com/example/scp2/pull/202"])

    const fixed = { ...roster, text: roster.text.replace("BROKEN confirmed; fix PR #307", "running; fix PR #307") }
    await applyImport(planImport(moved, fixed, { ...opts, repos: { platform: "example/platform", scp: "example/scp2" } }), obj, id)
    expect((await obj.get(handoff.id)).health).toBe("on_track")
  })

  test("repeated entries that moved are conflicts, never swapped onto each other's items", async () => {
    const home = objHome()
    let n = 0
    const id = () => `c${++n}`
    const one = "- 💡 **Same title** (2026-12-01) first body"
    const two = "- 💡 **Same title** (2026-12-01) second body"
    const source = (lines: string[]) => ({ text: `## Topic\n${lines.join("\n")}`, source: "ledger.md" })
    const first = await applyImport(planImport(source([one, two]), undefined, opts), home.human, id)
    expect(first.failed).toEqual([])
    const bodies = async () =>
      Object.fromEntries((await home.items(opts.space)).filter((row) => row.title === "Same title").map((row) => [row.id, splitImportBody(row.body).text]))
    const before = await bodies()
    expect(Object.values(before).sort()).toEqual(["💡 **Same title** (2026-12-01) first body", "💡 **Same title** (2026-12-01) second body"])
    const reversed = await applyImport(planImport(source([two, one]), undefined, opts), home.human, id)
    expect(reversed.updated).toEqual([])
    expect(reversed.conflicts.map((row) => row.item).sort()).toEqual(Object.keys(before).sort())
    expect(await bodies()).toEqual(before)
    const inserted = await applyImport(planImport(source(["- 💡 **Same title** (2026-12-01) new body", one, two]), undefined, opts), home.human, id)
    expect(inserted.created).toEqual([])
    expect(inserted.failed.map((row) => row.error)).toEqual([AMBIGUOUS])
    expect(await bodies()).toEqual(before)
    const appended = await applyImport(planImport(source([one, two, "- 💡 **Same title** (2026-12-01) third body"]), undefined, opts), home.human, id)
    expect(appended).toMatchObject({ updated: [], conflicts: [], failed: [] })
    expect(appended.created).toHaveLength(1)
  })

  test("removing the first of two repeated entries is a conflict, never the second entry written onto the first's item", async () => {
    const home = objHome()
    let n = 0
    const id = () => `c${++n}`
    const one = "- 💡 **Same title** (2026-12-01) first body"
    const two = "- 💡 **Same title** (2026-12-01) second body"
    const source = (lines: string[]) => ({ text: `## Topic\n${lines.join("\n")}`, source: "ledger.md" })
    await applyImport(planImport(source([one, two]), undefined, opts), home.human, id)
    const bodies = async () =>
      Object.fromEntries((await home.items(opts.space)).filter((row) => row.title === "Same title").map((row) => [row.id, splitImportBody(row.body).text]))
    const before = await bodies()
    const removed = await applyImport(planImport(source([two]), undefined, opts), home.human, id)
    expect(removed).toMatchObject({ created: [], updated: [], failed: [] })
    expect(removed.conflicts).toHaveLength(1)
    expect(await bodies()).toEqual(before)
    const unchanged = await applyImport(planImport(source([one]), undefined, opts), home.human, id)
    expect(unchanged).toMatchObject({ created: [], updated: [], conflicts: [], failed: [] })
  })

  test("a reapplied import keeps the title and meta of a link the item already has", async () => {
    const home = objHome()
    let n = 0
    const id = () => `c${++n}`
    const url = "https://github.com/example/platform/pull/1042"
    const entry = (body: string) => ({ text: `## Topic\n- 💡 **Linked** (2026-12-01) ${body} ${url}`, source: "ledger.md" })
    await applyImport(planImport(entry("first"), undefined, opts), home.human, id)
    const item = (await home.items(opts.space)).find((row) => row.title === "Linked")!
    const [link] = await home.links(item.id)
    await home.human.put("link", { id: link!.id, title: "the fix", meta: { imported: "ledger.md", number: 1042, state: "open", checks: "pass" } })
    const report = await applyImport(planImport(entry("edited"), undefined, opts), home.human, id)
    expect(report.updated).toHaveLength(1)
    const [after] = (await home.human.records("link", { item: item.id }, { limit: 200 })).records as unknown as {
      title: string
      meta: Record<string, unknown>
    }[]
    expect(after!.title).toBe("the fix")
    expect(after!.meta).toEqual({ imported: "ledger.md", number: 1042, state: "open", checks: "pass" })
  })

  test("an import pages within a home's lower objPageMax", async () => {
    const home = objHome({ objPageMax: 50 })
    let n = 0
    const report = await applyImport(planImport(ledger, roster, opts), home.human, () => `c${++n}`, 50)
    expect(report.failed).toEqual([])
    const again = await applyImport(planImport(ledger, roster, opts), home.human, () => `c${++n}`, 50)
    expect(again).toMatchObject({ created: [], updated: [], conflicts: [], failed: [] })
  })

  test("a reapplied import removes a dropped source link on any page of the item's links", async () => {
    const home = objHome()
    let n = 0
    const id = () => `c${++n}`
    const with_ = (link: string) => ({ text: `## Topic\n- 💡 **Linked** (2026-12-01) see ${link}`, source: "ledger.md" })
    await applyImport(planImport(with_("https://example.com/a"), undefined, opts), home.human, id)
    const item = (await home.items(opts.space)).find((row) => row.title === "Linked")!
    for (let i = 0; i < 200; i++) await home.human.put("link", { item: item.id, url: `https://example.com/other/${i}`, kind: "doc" })
    await applyImport(planImport(with_("https://example.com/z"), undefined, opts), home.human, id)
    const urls = async () => {
      const all: string[] = []
      let cursor: string | null = null
      do {
        const page = await home.human.records("link", { item: item.id }, { limit: 200, ...(cursor ? { cursor } : {}) })
        all.push(...(page.records as unknown as { url: string }[]).map((link) => link.url))
        cursor = page.cursor ?? null
      } while (cursor)
      return all
    }
    expect(await urls()).toContain("https://example.com/z")
    const dropped = await applyImport(planImport(with_("https://example.com/y"), undefined, opts), home.human, id)
    expect(dropped.updated).toHaveLength(1)
    const after = await urls()
    expect(after).toContain("https://example.com/y")
    expect(after).not.toContain("https://example.com/z")
    expect(after).not.toContain("https://example.com/a")
    expect(after).toHaveLength(201)
  })

  test("a lane's key spells a character outside the key's set as one dash, and finds an item an import keyed by UTF-16 units", async () => {
    const home = objHome()
    const roster = (status: string) => ({
      text: `# Roster\n| lane | slice | branch | status |\n|---|---|---|---|\n| ui🚀 | the ui | feat/ui | ${status} |`,
      source: "roster.md",
    })
    const [, lane] = planImport(undefined, roster("running"), opts).items
    expect(lane).toMatchObject({ ext_key: "roster:ui-", legacy_key: "roster:ui--" })
    const old = await home.human.spaceCreate({ slug: "scp", key: "SCP" })
    expect(old).toBeDefined()
    const created = await home.human.create({ space: "scp", kind: "project", title: "ui🚀: the ui", ext_key: "roster:ui--", body: "by an earlier import" })
    let n = 0
    const report = await applyImport(planImport(undefined, roster("running"), opts), home.human, () => `c${++n}`)
    expect(report.created).toEqual(["roster:init"])
    expect(report.conflicts).toEqual([{ ext_key: "roster:ui-", item: created.id }])
    expect((await home.items(opts.rosterSpace)).filter((row) => row.kind === "project")).toHaveLength(1)
  })

  test("removing the first of two repeated lanes an earlier import keyed by UTF-16 units is a conflict, never the second written onto the first's item", async () => {
    const home = objHome()
    let n = 0
    const id = () => `c${++n}`
    const roster = (slices: string[]) => ({
      text: `# Roster\n| lane | slice | branch | status |\n|---|---|---|---|\n${slices.map((slice) => `| ui🚀 | ${slice} | feat/ui | running |`).join("\n")}`,
      source: "roster.md",
    })
    const earlier = planImport(undefined, roster(["first", "second"]), opts)
    earlier.items = earlier.items.map(({ legacy_key, ...row }) => ({ ...row, ext_key: legacy_key ?? row.ext_key }))
    expect(earlier.items.map((row) => row.ext_key)).toEqual(["roster:init", "roster:ui--", "roster:ui--.2"])
    await applyImport(earlier, home.human, id)
    const titles = async () => (await home.items(opts.rosterSpace)).filter((row) => row.kind === "project").map((row) => [row.ext_key, row.title])
    const before = await titles()
    const removed = await applyImport(planImport(undefined, roster(["second"]), opts), home.human, id)
    expect(removed).toMatchObject({ created: [], updated: [], failed: [] })
    expect(removed.conflicts).toHaveLength(1)
    expect(await titles()).toEqual(before)
  })

  test("a lane whose current key holds another lane's item an earlier import wrote keeps its own item under its earlier key", async () => {
    const home = objHome()
    let n = 0
    const id = () => `c${++n}`
    const roster = (lanes: string[]) => ({
      text: `# Roster\n| lane | slice | branch | status |\n|---|---|---|---|\n${lanes.map((lane) => `| ${lane} | the ${lane} | feat/ui | running |`).join("\n")}`,
      source: "roster.md",
    })
    const earlier = planImport(undefined, roster(["ui-", "ui🚀"]), opts)
    expect(earlier.items.map((row) => [row.ext_key, row.legacy_key])).toEqual([
      ["roster:init", undefined],
      ["roster:ui-", undefined],
      ["roster:ui-.2", "roster:ui--"],
    ])
    earlier.items = earlier.items.map(({ legacy_key, ...row }) => ({ ...row, ext_key: legacy_key ?? row.ext_key }))
    await applyImport(earlier, home.human, id)
    const titles = async () =>
      (await home.items(opts.rosterSpace))
        .filter((row) => row.kind === "project")
        .map((row) => [row.ext_key, row.title])
        .sort()
    const before = await titles()
    expect(before).toEqual([
      ["roster:ui-", "ui-: the ui-"],
      ["roster:ui--", "ui🚀: the ui🚀"],
    ])
    const both = await applyImport(planImport(undefined, roster(["ui-", "ui🚀"]), opts), home.human, id)
    expect(both).toMatchObject({ created: [], updated: [], conflicts: [], failed: [] })
    const removed = await applyImport(planImport(undefined, roster(["ui🚀"]), opts), home.human, id)
    expect(removed).toMatchObject({ created: [], updated: [], conflicts: [], failed: [] })
    expect(removed.unchanged).toContain("roster:ui-")
    expect(await titles()).toEqual(before)
  })

  test("a lane whose current and earlier keys hold two items that both or neither name it is left for a person", async () => {
    const roster = { text: "# Roster\n| lane | slice | branch | status |\n|---|---|---|---|\n| ui🚀 | the ui | feat/ui | running |", source: "roster.md" }
    for (const [one, two] of [
      ["ui-: one", "ui?: two"],
      ["ui🚀: one", "ui🚀: two"],
    ]) {
      const home = objHome()
      let n = 0
      const id = () => `c${++n}`
      await home.human.spaceCreate({ slug: "scp", key: "SCP" })
      await home.human.create({ space: "scp", kind: "project", title: one!, ext_key: "roster:ui-", body: "one" })
      await home.human.create({ space: "scp", kind: "project", title: two!, ext_key: "roster:ui--", body: "two" })
      const titles = async () => (await home.items(opts.rosterSpace)).filter((row) => row.kind === "project").map((row) => [row.ext_key, row.title, row.body])
      const before = await titles()
      const report = await applyImport(planImport(undefined, roster, opts), home.human, id)
      expect(report).toMatchObject({ created: ["roster:init"], updated: [], conflicts: [], failed: [{ ext_key: "roster:ui-", error: TWO_KEYS }] })
      expect(await titles()).toEqual(before)
    }
  })

  test("a source file name with spaces still reads back from the footer", () => {
    const [row] = planImport({ text: "## T\n- 💡 **Idea** (2026-12-01)", source: "feature ledger.md" }, undefined, opts).items
    expect(splitImportBody(row!.body).sha).toBe(row!.sha)
  })
})
