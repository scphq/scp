import { afterEach, describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { type Envelope, OUTBOX_WARNING, RelayError, type RolloutStatus, type SendResult } from "@scp-dev/core"
import { RelayClient } from "./client"
import { type Broker, startBroker } from "./server"
import { type FakeHubServer, startFakeHubServer } from "./testing"

const TOKEN = `hub-cred-${"r".repeat(32)}`
const cleanups: (() => Promise<void> | void)[] = []
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn()
})

async function waitFor<T>(fn: () => T | Promise<T>, what: string, ms = 10_000): Promise<NonNullable<T>> {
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

async function machine(fake: FakeHubServer, name: string): Promise<{ broker: Broker; lines: string[] }> {
  const root = mkdtempSync(join(tmpdir(), `relay-rollout-${name}-`))
  const lines: string[] = []
  const broker = await startBroker({
    dir: join(root, "state"),
    policyPath: join(root, "policy.json"),
    idleMs: 0,
    log: (line) => lines.push(line),
    bridge: { url: fake.url, token: TOKEN, machine: name, backoff: { minMs: 20, maxMs: 100 }, injectBackoffMs: 20 },
  })
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  cleanups.push(() => broker.stop())
  await waitFor(() => broker.bridge!.status().connected, `${name}'s bridge`)
  return { broker, lines }
}

async function agent(broker: Broker, handle: string) {
  const client = await RelayClient.connect(broker.socket)
  cleanups.push(() => client.close())
  await client.hello({ claim: { handle, harness: "claude-code" } })
  return client
}

const updating = (id: string, timing: Partial<RolloutStatus> = {}): RolloutStatus => ({ id, state: "updating", wait_s: 300, poll_s: 1, jitter_s: 1, ...timing })
const bridgeLines = (lines: string[]) => lines.filter((line) => /^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z relay bridge:/.test(line))

describe("a hub rollout", () => {
  test("the bridge shows updating, logs it once, makes no link attempt until the rollout is done, then links again within the spread", async () => {
    const fake = hubServer()
    const { broker, lines } = await machine(fake, "a")
    const before = bridgeLines(lines).length
    fake.rollout(updating("r1"))
    fake.drain("ada", { id: "r1", wait_s: 300, poll_s: 1, jitter_s: 1 })

    const status = await waitFor(() => (broker.bridge!.status().state === "updating" ? broker.bridge!.status() : null), "updating")
    expect(status).toMatchObject({ connected: false, state: "updating", rollout: { id: "r1" }, last_error: null })
    const upgrades = fake.upgrades.length
    await Bun.sleep(2500)
    expect(fake.upgrades.length).toBe(upgrades)
    expect(broker.bridge!.status().state).toBe("updating")

    const done = Date.now()
    fake.rollout({ ...updating("r1"), state: "done" })
    await waitFor(() => broker.bridge!.status().connected, "linked again", 5000)
    expect(fake.upgrades.at(-1)! - done).toBeLessThan(1000 + 1000 + 500)
    expect(broker.bridge!.status()).toMatchObject({ state: "linked", rollout: null, last_error: null })

    const logged = bridgeLines(lines).slice(before)
    expect(logged.filter((line) => line.includes("hub updating (rollout r1), reconnecting when it's done"))).toHaveLength(1)
    expect(logged.filter((line) => line.includes("not linked to the hub"))).toEqual([])
    expect(logged.at(-1)).toContain("linked to")

    const observer = await RelayClient.connect(broker.socket)
    cleanups.push(() => observer.close())
    await observer.hello({ observe: true })
    expect(await observer.request<unknown>("cloud_status")).toMatchObject({ state: "linked", rollout: null })
  }, 20_000)

  test("without a rollout, a dropped link goes through the usual backoff and never shows updating", async () => {
    const fake = hubServer()
    const { broker, lines } = await machine(fake, "a")
    const states = new Set<string>()
    const watching = setInterval(() => states.add(broker.bridge!.status().state), 5)
    cleanups.push(() => clearInterval(watching))
    const upgrades = fake.upgrades.length
    fake.drop("ada", "a")
    await waitFor(() => fake.upgrades.length > upgrades && broker.bridge!.status().connected, "linked again")
    expect(states.has("updating")).toBe(false)
    expect(bridgeLines(lines).some((line) => line.includes("disconnected (1012"))).toBe(true)
  })

  test("a link that drops without a notice while the hub's status says updating waits on that rollout", async () => {
    const fake = hubServer()
    const { broker } = await machine(fake, "a")
    fake.rollout(updating("r2"))
    fake.drop("ada", "a")
    await waitFor(() => broker.bridge!.status().rollout?.id === "r2", "updating on r2")
    const upgrades = fake.upgrades.length
    await Bun.sleep(1500)
    expect(fake.upgrades.length).toBe(upgrades)
    fake.rollout({ ...updating("r2"), state: "done" })
    await waitFor(() => broker.bridge!.status().connected, "linked again", 5000)
  }, 15_000)

  test("a restarted hub that answers under a new id ends the wait, and the bridges link again spread over the jitter", async () => {
    const fake = hubServer()
    const machines = await Promise.all(["a", "b", "c", "d"].map((name) => machine(fake, name)))
    fake.rollout(updating("old-instance"))
    fake.drain("ada", { id: "old-instance", wait_s: 300, poll_s: 1, jitter_s: 3 })
    await waitFor(() => machines.every(({ broker }) => broker.bridge!.status().state === "updating"), "all updating")
    const done = Date.now()
    fake.rollout({ ...updating("new-instance"), state: "done" })
    await waitFor(() => machines.every(({ broker }) => broker.bridge!.status().connected), "all linked", 10_000)
    const relinks = fake.upgrades.filter((at) => at >= done)
    expect(relinks.length).toBeGreaterThanOrEqual(4)
    expect(Math.max(...relinks) - Math.min(...relinks)).toBeGreaterThan(150)
  }, 20_000)
})

describe("the outbox", () => {
  test("sends made while the hub is updating are kept, answered queued, and sent in order once the bridge links again", async () => {
    const fake = hubServer()
    const a = await machine(fake, "a")
    const b = await machine(fake, "b")
    const impl = await agent(a.broker, "impl")
    const review = await agent(b.broker, "review")
    await waitFor(() => a.broker.core.remoteViews().some((v) => v.machine === "b" && v.address.endsWith("/review")), "b/review on a")

    fake.rollout(updating("r3"))
    fake.drain("ada", { id: "r3", wait_s: 300, poll_s: 1, jitter_s: 0 })
    await waitFor(() => a.broker.bridge!.status().state === "updating" && b.broker.bridge!.status().state === "updating", "both updating")

    const first = await impl.request<SendResult>("send", { to: "b/review", body: "first while updating", client_id: "cid-1" })
    const second = await impl.request<SendResult>("send", { to: "b/review", body: "second while updating" })
    expect(first).toMatchObject({ id: "cid-1", queued: true, deliveries: [], warnings: [OUTBOX_WARNING] })
    expect(second.queued).toBe(true)
    expect(first.thread).toMatch(/^thr_/)
    expect(await impl.request<SendResult>("send", { to: "b/review", body: "first while updating", client_id: "cid-1" })).toEqual(first)
    expect(fake.hub("ada").overview().activity).toEqual([])

    fake.rollout({ ...updating("r3"), state: "done" })
    const got = await waitFor(async () => {
      const { messages } = await review.request<{ messages: Envelope[] }>("inbox", { wait_s: 1 })
      return messages.length >= 2 ? messages : null
    }, "both kept messages")
    expect(got.map((m) => m.body.text)).toEqual(["first while updating", "second while updating"])
    expect(got.map((m) => m.thread)).toEqual([first.thread, second.thread])
    expect(await impl.request<SendResult>("send", { to: "b/review", body: "first while updating", client_id: "cid-1" })).toMatchObject({
      duplicate: true,
      thread: first.thread,
    })
  }, 20_000)

  test("while the bridge is down but the hub is not updating, a send is still refused unavailable and nothing is kept", async () => {
    const fake = hubServer()
    const a = await machine(fake, "a")
    await machine(fake, "b")
    const impl = await agent(a.broker, "impl")
    await waitFor(() => a.broker.core.remoteViews().some((v) => v.machine === "b"), "b on a")
    await agent((await machine(fake, "c")).broker, "review")
    await waitFor(() => a.broker.core.remoteViews().some((v) => v.machine === "c" && v.address.endsWith("/review")), "c/review on a")
    await fake.stop()
    await waitFor(() => !a.broker.bridge!.status().connected, "a unlinked")
    const refused = await impl.request("send", { to: "c/review", body: "nobody keeps this" }).then(
      () => null,
      (error: unknown) => error,
    )
    expect(refused).toBeInstanceOf(RelayError)
    expect((refused as RelayError).code).toBe("unavailable")
    expect(a.broker.bridge!.status().state).not.toBe("updating")
  })
})
