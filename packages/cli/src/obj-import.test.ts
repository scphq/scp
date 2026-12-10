import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { join } from "node:path"
import type { ObjItemView } from "@scp-dev/core"
import { applyImport, parseLedger, parseRoster, planImport, splitImportBody } from "./obj-import"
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

  test("a source file name with spaces still reads back from the footer", () => {
    const [row] = planImport({ text: "## T\n- 💡 **Idea** (2026-12-01)", source: "feature ledger.md" }, undefined, opts).items
    expect(splitImportBody(row!.body).sha).toBe(row!.sha)
  })
})
