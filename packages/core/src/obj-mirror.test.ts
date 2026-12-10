import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { ObjectivesClient } from "./obj-client"
import type { ObjMirror, ObjMirrorChange, ObjMirrorConflict, ObjMirrorPushed, ObjMirrorResolution } from "./obj-mirror"
import type { ObjEvent, ObjItemView } from "./obj-types"
import { type ObjHost, Objectives } from "./objectives"
import { RelayError } from "./protocol"

function engine(): ObjectivesClient {
  const db = new Database(":memory:")
  let now = Date.parse("2026-12-10T09:00:00Z")
  const host = {
    home: () => "local",
    isHome: (s: string) => s === "local",
    now: () => (now += 1000),
    hash: (v: string) => v,
    principal: (id: string) => (id === "ep_h" ? { id, kind: "human" as const, address: "local/", name: "h" } : null),
    resolve: () => null,
    ancestors: () => [],
    authority: () => false,
    steward: (id: string) => id === "ep_h",
    myAgents: () => "all" as const,
    endpoint: () => null,
    request: () => {
      throw new RelayError("not_found", "no endpoint")
    },
    redact: (t: string) => t,
    startChat: () => {},
    endChat: () => {},
    chatMessage: () => {},
    purgeThread: () => {},
    secret: () => null,
    deliver: () => {},
    emit: () => {},
  } as unknown as ObjHost
  const obj = new Objectives({ all: <T>(q: string, ...p: (string | number | null)[]) => db.query(q).all(...p) as T[] }, (fn) => db.transaction(fn)(), host)
  obj.migrate()
  const caller = { principal: "ep_h", kind: "human" as const, steward: true }
  return new ObjectivesClient(async (method, params) => obj.call(caller, method, params))
}

/** an external tracker held in memory: issues with a title, a done flag and a version that grows with each change */
interface MemIssue {
  id: string
  title: string
  done: boolean
  version: number
}

/** `synced_version` holds the SCP version and the external version of the last sync, as `<scp>:<external>` */
const synced = (scp: number, ext: number) => `${scp}:${ext}`
const parseSynced = (v: string | undefined) => {
  const [scp, ext] = (v ?? "0:0").split(":").map(Number)
  return { scp: scp!, ext: ext! }
}

class MemoryMirror implements ObjMirror<MemIssue> {
  readonly system = "mem"
  readonly issues = new Map<string, MemIssue>()
  readonly log: { id: string; at: number }[] = []
  conflicts: ObjMirrorConflict<MemIssue>[] = []
  ifVersions: number[] = []
  /** runs between reading an item and writing its entry back, to stand for a concurrent change */
  meanwhile: (() => Promise<void>) | null = null

  constructor(
    private readonly client: ObjectivesClient,
    private readonly space: string,
  ) {}

  write(id: string, fields: Partial<Omit<MemIssue, "id" | "version">>): void {
    const was = this.issues.get(id) ?? { id, title: "", done: false, version: 0 }
    this.issues.set(id, { ...was, ...fields, version: was.version + 1 })
    this.log.push({ id, at: this.log.length + 1 })
  }

  async pull(since: string | null) {
    const after = since === null ? 0 : Number(since)
    const seen = new Set<string>()
    const changes: ObjMirrorChange<MemIssue>[] = []
    for (const { id } of this.log.filter((e) => e.at > after).reverse()) {
      if (seen.has(id)) continue
      seen.add(id)
      const issue = this.issues.get(id)!
      changes.unshift({ kind: "item", external: { id: issue.id, synced_version: String(issue.version) }, data: { ...issue } })
    }
    return { changes, cursor: String(this.log.length) }
  }

  map_in(change: ObjMirrorChange<MemIssue>) {
    return { kind: "item" as const, fields: { title: change.data.title, state: change.data.done ? "done" : "todo" } }
  }

  map_out(item: ObjItemView): MemIssue {
    return { id: item.external[this.system]?.id ?? `MEM-${item.number}`, title: item.title, done: item.state_category === "completed", version: 0 }
  }

  resolve(conflict: ObjMirrorConflict<MemIssue>): ObjMirrorResolution {
    this.conflicts.push(conflict)
    return { set: { title: `${conflict.item.title} / ${conflict.change.data.title}` } }
  }

  async push(event: ObjEvent): Promise<ObjMirrorPushed | null> {
    if (event.type === "external" || !event.item) return null
    const item = await this.client.get(event.item)
    const out = this.map_out(item)
    await this.meanwhile?.()
    this.write(out.id, { title: out.title, done: out.done })
    const entry = { id: out.id, synced_version: synced(item.version + 1, this.issues.get(out.id)!.version) }
    this.ifVersions.push(item.version)
    await this.client.update(item.id, { external: { [this.system]: entry } }, { if_version: item.version })
    return { kind: "item", target: item.id, external: entry, version: item.version }
  }

  /** one pass in: creates or updates the linked items, sending a field both sides changed to `resolve` */
  async syncIn(since: string | null): Promise<string | null> {
    const { changes, cursor } = await this.pull(since)
    for (const change of changes) {
      const fields = this.map_in(change).fields as { title: string; state: string }
      const ext = Number(change.external.synced_version)
      const found = (await this.client.items({ space: this.space, filter: `ext:${this.system}:${change.external.id}` })).items[0]
      if (!found) {
        await this.client.create({
          space: this.space,
          kind: "issue",
          ...fields,
          external: { [this.system]: { id: change.external.id, synced_version: synced(1, ext) } },
        })
        continue
      }
      const item = await this.client.get(found.id)
      const last = parseSynced(item.external[this.system]?.synced_version)
      let set: Record<string, unknown> = { ...fields }
      if (item.version > last.scp && ext > last.ext) {
        const differing = (["title", "state"] as const).filter((f) => item[f] !== fields[f]).map((f) => ({ field: f, scp: item[f], external: fields[f] }))
        if (differing.length) {
          const decided = await this.resolve({ system: this.system, item, change, fields: differing })
          set = "set" in decided ? { ...decided.set } : decided.take === "scp" ? {} : { ...fields }
        }
      }
      await this.client.update(
        item.id,
        { ...set, external: { [this.system]: { id: change.external.id, synced_version: synced(item.version + 1, ext) } } },
        {
          if_version: item.version,
        },
      )
    }
    return cursor
  }
}

test("a mirror implements the interface against ObjectivesClient: pull and map_in create and link, push writes back with if_version", async () => {
  const client = engine()
  await client.spaceCreate({ slug: "scp", key: "SCP" })
  const mirror = new MemoryMirror(client, "scp")
  mirror.write("MEM-7", { title: "from outside" })
  const cursor = await mirror.syncIn(null)
  const [made] = (await client.items({ space: "scp", filter: "ext:mem:MEM-7" })).items
  expect(made).toMatchObject({ title: "from outside", state: "todo", external: { mem: { id: "MEM-7", synced_version: "1:1" } } })
  expect(await mirror.syncIn(cursor)).toBe(cursor)

  const local = await client.create({ space: "scp", kind: "issue", title: "from SCP", state: "todo" })
  const created = (await client.events("scp", { item: local.id })).events.find((e) => e.type === "created")!
  const pushed = await mirror.push(created)
  expect(pushed).toMatchObject({ target: local.id, external: { id: "MEM-2" }, version: local.version })
  expect(mirror.ifVersions).toEqual([local.version])
  expect(mirror.issues.get("MEM-2")).toMatchObject({ title: "from SCP", done: false })
  const linked = await client.get(local.id)
  expect(linked.external.mem).toEqual({ id: "MEM-2", synced_version: `${local.version + 1}:1` })
  expect(linked.version).toBe(local.version + 1)
  const last = (await client.events("scp", { item: local.id })).events.at(-1)!
  expect(last.type).toBe("external")
  expect(await mirror.push(last)).toBeNull()

  mirror.meanwhile = async () => {
    await client.update(local.id, { title: "changed meanwhile" })
  }
  await expect(mirror.push(created)).rejects.toMatchObject({ code: "conflict" })
  expect(mirror.ifVersions.at(-1)).toBe(linked.version)
})

test("a field both sides changed since the last sync reaches resolve, and its answer is written with if_version", async () => {
  const client = engine()
  await client.spaceCreate({ slug: "scp", key: "SCP" })
  const mirror = new MemoryMirror(client, "scp")
  mirror.write("MEM-1", { title: "shared" })
  const cursor = await mirror.syncIn(null)
  const [item] = (await client.items({ space: "scp", filter: "ext:mem:MEM-1" })).items
  await client.update(item!.id, { title: "ours" })
  mirror.write("MEM-1", { title: "theirs" })
  await mirror.syncIn(cursor)
  expect(mirror.conflicts).toHaveLength(1)
  expect(mirror.conflicts[0]!.fields).toEqual([{ field: "title", scp: "ours", external: "theirs" }])
  const after = await client.get(item!.id)
  expect(after.title).toBe("ours / theirs")
  expect(parseSynced(after.external.mem?.synced_version)).toEqual({ scp: after.version, ext: 2 })
})
