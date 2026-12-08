import { Database } from "bun:sqlite"
import { afterEach, describe, expect, setDefaultTimeout, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { type Envelope, PROTOCOL, type SendResult, type Sql, type SqlValue } from "@scp-dev/core"
import { FederatedCore, PART_BYTES, PART_VIEWS, type RemoteView } from "@scp-dev/hub"
import { relaySocketUrl } from "./bridge"
import { RelayClient } from "./client"
import { type Broker, startBroker } from "./server"
import { type FakeHubServer, startFakeHubServer } from "./testing"

setDefaultTimeout(60_000)

const TOKEN = `hub-cred-${"t".repeat(32)}`

const cleanups: (() => Promise<void> | void)[] = []
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn()
})

async function waitFor<T>(fn: () => T | Promise<T>, what: string, ms = 20_000): Promise<NonNullable<T>> {
  const deadline = Date.now() + ms
  for (;;) {
    const value = await fn()
    if (value) return value as NonNullable<T>
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`)
    await Bun.sleep(20)
  }
}

function hubServer(): FakeHubServer {
  const fake = startFakeHubServer({ tokens: { [TOKEN]: { tokenId: "tok_1", user: "ada" } } })
  cleanups.push(() => fake.stop())
  return fake
}

async function machine(fake: FakeHubServer, name: string, logs: string[] = []): Promise<Broker> {
  const root = mkdtempSync(join(tmpdir(), `relay-parts-${name}-`))
  const broker = await startBroker({
    dir: join(root, "state"),
    policyPath: join(root, "policy.json"),
    idleMs: 0,
    log: (line) => logs.push(line),
    bridge: { url: fake.url, token: TOKEN, machine: name, backoff: { minMs: 20, maxMs: 100 }, injectBackoffMs: 20, localFlushMs: 20 },
  })
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  cleanups.push(() => broker.stop())
  await waitFor(() => broker.bridge!.status().connected, `${name}'s bridge`)
  return broker
}

type Frame = { id?: number; method?: string; params?: Record<string, unknown>; result?: Record<string, unknown>; error?: { message: string } }

/** a bridge socket that skips the local broker and keeps every frame the hub sends it */
async function wire(fake: FakeHubServer) {
  const ws = new WebSocket(relaySocketUrl(fake.url), { headers: { Authorization: `Bearer ${TOKEN}` } } as unknown as string[])
  cleanups.push(() => ws.close())
  const frames: Frame[] = []
  ws.addEventListener("message", (event) => frames.push(JSON.parse(String(event.data)) as Frame))
  await new Promise((resolve, reject) => {
    ws.addEventListener("open", resolve)
    ws.addEventListener("error", reject)
  })
  let next = 1
  const call = async (method: string, params: object) => {
    const id = next++
    ws.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }))
    const frame = await waitFor(() => frames.find((f) => f.id === id), `${method} answer`)
    if (frame.error) throw new Error(`${method}: ${frame.error.message}`)
    return frame.result!
  }
  return { frames, call, endpoints: () => frames.filter((f) => f.method === "endpoints").map((f) => f.params!) }
}

const views = (hibernated: number, live: number) => [
  ...Array.from({ length: hibernated }, (_, i) => ({
    address: `local/h${i}`,
    kind: "agent",
    harness: "claude-code",
    presence: "hibernated",
    wake: "hook:vm",
    tree: `h${i}`,
    parent_ep: null,
    depth: 0,
  })),
  ...Array.from({ length: live }, (_, i) => ({
    address: `local/live${i}`,
    kind: "agent",
    harness: "claude-code",
    presence: "online",
    tree: `live${i}`,
    parent_ep: null,
    depth: 0,
  })),
]

/** mirrors `list` as machine `name`'s full mirror, in sync parts of at most 1000 views */
async function mirrorBig(fake: FakeHubServer, name: string, list: object[]) {
  const big = await wire(fake)
  await big.call("hello", { protocol: PROTOCOL, machine: name, bridge: true })
  const parts = Math.ceil(list.length / 1000)
  for (let i = 0; i < parts; i++)
    await big.call("mirror", { endpoints: list.slice(i * 1000, (i + 1) * 1000), full: i === 0, sync: { id: `s-${name}`, part: i + 1, parts } })
  await big.call("subscribe", { after: 0 })
  return big
}

const on = (broker: Broker, name: string) => broker.core.remoteViews().filter((view) => view.machine === name)

describe("endpoint lists past one part", () => {
  test("a fresh broker lists every row of a machine with 6000 hibernated and 30 live agents, and a send reaches a live one", async () => {
    const fake = hubServer()
    const big = await mirrorBig(fake, "big", views(6000, 30))
    const logs: string[] = []
    const b = await machine(fake, "b", logs)
    await waitFor(() => on(b, "big").length === 6030, "6030 rows of big on b")
    expect(on(b, "big").filter((view) => view.presence === "hibernated")).toHaveLength(6000)
    expect(logs.filter((line) => line.includes("were not applied"))).toEqual([])
    const client = await RelayClient.connect(b.socket)
    cleanups.push(() => client.close())
    await client.hello({ claim: { handle: "sender", harness: "claude-code" } })
    const sent = await client.request<SendResult>("send", { to: "big/live7", body: "hi" })
    expect(sent.deliveries).toHaveLength(1)
    const delivered = await waitFor(() => big.frames.find((f) => f.method === "deliver"), "the delivery on big")
    expect(delivered.params!.endpoint).toBe("big/live7")
    expect((delivered.params!.message as Envelope).body.text).toBe("hi")
  })

  test("a paged hello names the machines over one part in follow and sends each in parts right after it, every part within the bounds", async () => {
    const fake = hubServer()
    await mirrorBig(fake, "big", views(6000, 30))
    await mirrorBig(fake, "small", views(0, 3))
    const fresh = await wire(fake)
    const hello = await fresh.call("hello", { protocol: PROTOCOL, machine: "fresh", bridge: true, parts: true })
    expect(hello.capabilities).toContain("endpoint_parts")
    expect(hello.follow).toEqual(["big"])
    expect((hello.endpoints as RemoteView[]).map((view) => view.machine)).toEqual(["small", "small", "small"])
    const parts = await waitFor(() => {
      const sent = fresh.endpoints()
      return sent.length >= 2 && (sent.at(-1)!.sync as { part: number; parts: number }).part === (sent.at(-1)!.sync as { parts: number }).parts ? sent : null
    }, "every part")
    expect(parts.every((p) => p.machine === "big")).toBe(true)
    expect(parts.map((p) => p.full)).toEqual(parts.map((_, i) => i === 0))
    for (const part of parts) {
      expect((part.endpoints as unknown[]).length).toBeLessThanOrEqual(PART_VIEWS)
      expect(JSON.stringify(part.endpoints).length).toBeLessThanOrEqual(PART_BYTES)
    }
    expect(parts.reduce((sum, p) => sum + (p.endpoints as unknown[]).length, 0)).toBe(6030)
    expect(fresh.frames.findIndex((f) => f.result === hello)).toBeLessThan(fresh.frames.findIndex((f) => f.method === "endpoints"))
  })

  test("a hello that does not ask for parts gets today's single list, and a small list stays one frame for a bridge that asks", async () => {
    const fake = hubServer()
    await mirrorBig(fake, "big", views(6000, 30))
    const old = await wire(fake)
    const hello = await old.call("hello", { protocol: PROTOCOL, machine: "old", bridge: true })
    expect(hello.follow).toBeUndefined()
    expect((hello.endpoints as unknown[]).length).toBe(6030)
    const fake2 = hubServer()
    await mirrorBig(fake2, "small", views(10, 3))
    const asks = await wire(fake2)
    const small = await asks.call("hello", { protocol: PROTOCOL, machine: "asks", bridge: true, parts: true })
    expect(small.follow).toBeUndefined()
    expect((small.endpoints as unknown[]).length).toBe(13)
    await Bun.sleep(100)
    expect(asks.endpoints()).toEqual([])
  })

  test("a full announcement past one part reaches a linked broker in parts, and a later full list marks what it left out offline", async () => {
    const fake = hubServer()
    const b = await machine(fake, "b")
    const big = await mirrorBig(fake, "big", views(6000, 30))
    await waitFor(() => on(b, "big").length === 6030, "6030 rows of big on b")
    const smaller = views(5000, 30)
    const parts = 6
    for (let i = 0; i < parts; i++)
      await big.call("mirror", { endpoints: smaller.slice(i * 1000, (i + 1) * 1000), full: i === 0, sync: { id: "again", part: i + 1, parts } })
    await waitFor(() => on(b, "big").filter((view) => view.presence === "hibernated").length === 5000, "5000 hibernated rows on b")
    const gone = on(b, "big").filter((view) => /\/h5\d\d\d$/.test(view.address))
    expect(gone).toHaveLength(1000)
    expect(gone.every((view) => view.presence === "offline")).toBe(true)
    expect(on(b, "big").filter((view) => view.presence === "online")).toHaveLength(30)
  })

  test("a delta past one part keeps the renames it carries in one frame, so a swap applies together", async () => {
    const fake = hubServer()
    const watcher = await wire(fake)
    await watcher.call("hello", { protocol: PROTOCOL, machine: "watcher", bridge: true, parts: true })
    const big = await wire(fake)
    await big.call("hello", { protocol: PROTOCOL, machine: "big", bridge: true })
    const count = 4000
    const list = Array.from({ length: count }, (_, i) => ({ address: `local/a${i}`, kind: "agent", title: "one" }))
    await big.call("mirror", { endpoints: list.slice(0, 2000), full: true, sync: { id: "s", part: 1, parts: 2 } })
    await big.call("mirror", { endpoints: list.slice(2000), full: false, sync: { id: "s", part: 2, parts: 2 } })
    const before = watcher.endpoints().length
    const delta = list.map((view) => ({ ...view, title: "two" }))
    delta[0] = { ...delta[0]!, was: `a${count - 1}` } as (typeof delta)[0]
    delta[count - 1] = { ...delta[count - 1]!, was: "a0" } as (typeof delta)[0]
    await big.call("mirror", { endpoints: delta, full: false })
    const frames = await waitFor(() => {
      const sent = watcher.endpoints().slice(before)
      return sent.reduce((sum, f) => sum + (f.endpoints as unknown[]).length, 0) >= count ? sent : null
    }, "the delta")
    expect(frames.length).toBeGreaterThan(1)
    const renames = frames.filter((f) => (f.endpoints as { was?: string }[]).some((view) => view.was !== undefined))
    expect(renames).toHaveLength(1)
    expect((renames[0]!.endpoints as { was?: string }[]).filter((view) => view.was !== undefined)).toHaveLength(2)
  })

  test("a receiver that applies lists as 1.9.0 does, ignoring sync, takes an announcement in parts as full then deltas and ends with every row", async () => {
    const fake = hubServer()
    const old = await wire(fake)
    await old.call("hello", { protocol: PROTOCOL, machine: "old", bridge: true })
    await mirrorBig(fake, "big", views(6000, 30))
    const parts = await waitFor(() => {
      const sent = old.endpoints().filter((p) => p.machine === "big")
      const last = sent.at(-1)?.sync as { part: number; parts: number } | undefined
      return last && last.part === last.parts ? sent : null
    }, "the parts")
    const db = new Database(":memory:")
    const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
    const released = new FederatedCore(sql, {
      machine: "old",
      hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex"),
      transaction: (fn) => db.transaction(fn)(),
    })
    released.migrate()
    for (const part of parts) released.mirror("big", part.endpoints, { full: part.full === true })
    const rows = released.remoteViews().filter((view) => view.machine === "big")
    expect(rows).toHaveLength(6030)
    expect(rows.filter((view) => view.presence === "hibernated")).toHaveLength(6000)
    expect(rows.filter((view) => view.presence === "online")).toHaveLength(30)
  })

  test("a hub that sends one list of 6030 rows, as hubs before parts do, still reaches a broker in full", async () => {
    const fake = hubServer()
    const hub = fake.hub("ada") as unknown as {
      helloParts: (views: RemoteView[]) => { endpoints: RemoteView[]; follow: Map<string, RemoteView[]> }
      endpointFrames: (params: Record<string, unknown>, own: boolean | undefined) => string[]
    }
    hub.helloParts = (list) => ({ endpoints: list, follow: new Map() })
    hub.endpointFrames = (params, own) => [
      JSON.stringify({ jsonrpc: "2.0", method: "endpoints", params: { ...params, ...(own === undefined ? {} : { own }) } }),
    ]
    await mirrorBig(fake, "big", views(6000, 30))
    const fresh = await machine(fake, "fresh")
    await waitFor(() => on(fresh, "big").length === 6030, "6030 rows of big from one hello list")
    const linked = await machine(fake, "linked")
    await mirrorBig(fake, "other", views(5000, 1))
    await waitFor(() => on(linked, "other").length === 5001, "5001 rows of other from one full announcement")
  })
})
