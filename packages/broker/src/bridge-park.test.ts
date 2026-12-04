import { afterEach, expect, setDefaultTimeout, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { type Broker, startBroker } from "./server"

setDefaultTimeout(20_000)

const cleanups: (() => Promise<void> | void)[] = []
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn()
})

type Mode = "ok" | "refuse" | "slow" | "revoke" | "deny" | "rollout" | "slowroll" | "silent"

/** a hub whose answer to a bridge's hello the test sets: link it, refuse it `unauthorized` (`slow`: after 500 ms), revoke it with 1008, deny the socket with 401, or turn it away with the rollout notice and 4012 (`slowroll`: after 500 ms) */
function scriptedHub(start: Mode) {
  let mode = start
  let updating = false
  let sockets = 0
  let hellos = 0
  const server = Bun.serve({
    port: 0,
    fetch(request, server) {
      if (new URL(request.url).pathname === "/v1/rollout")
        return updating ? Response.json({ id: "r9", state: "updating", wait_s: 300, poll_s: 60, jitter_s: 0 }) : new Response("not found", { status: 404 })
      sockets++
      if (mode === "deny") return new Response(JSON.stringify({ error: "revoked" }), { status: 401 })
      if (server.upgrade(request)) return undefined
      return new Response("not found", { status: 404 })
    },
    websocket: {
      message(ws, data) {
        const frame = JSON.parse(String(data)) as { id?: number; method?: string }
        if (frame.id === undefined) return
        if (frame.method === "hello") hellos++
        if (frame.method === "hello" && mode === "silent") return
        const refusal = JSON.stringify({
          jsonrpc: "2.0",
          id: frame.id,
          error: { code: -32000, message: "the token is not valid here", data: { code: "unauthorized" } },
        })
        if (frame.method === "hello" && mode === "refuse") return void ws.send(refusal)
        if (frame.method === "hello" && mode === "slow") return void setTimeout(() => ws.send(refusal), 500)
        const rollout = () => {
          ws.send(JSON.stringify({ jsonrpc: "2.0", method: "rollout", params: { id: "r1", wait_s: 300, poll_s: 60, jitter_s: 0 } }))
          ws.close(4012, "the hub is updating")
        }
        if (frame.method === "hello" && mode === "rollout") return rollout()
        if (frame.method === "hello" && mode === "slowroll") return void setTimeout(rollout, 500)
        if (frame.method === "hello" && mode === "revoke") {
          ws.send(JSON.stringify({ jsonrpc: "2.0", method: "revoked", params: { reason: "the token was revoked" } }))
          ws.close(1008, "the token was revoked")
          return
        }
        const result = frame.method === "hello" ? { account: "ada", endpoints: [], others: [] } : {}
        ws.send(JSON.stringify({ jsonrpc: "2.0", id: frame.id, result }))
      },
    },
  })
  cleanups.push(() => server.stop(true))
  return {
    url: `http://127.0.0.1:${server.port}`,
    set: (next: Mode) => {
      mode = next
    },
    updating: (on: boolean) => {
      updating = on
    },
    sockets: () => sockets,
    hellos: () => hellos,
  }
}

async function bridged(url: string, parkedMs: number, lines: string[], replyTimeoutMs?: number): Promise<Broker> {
  const root = mkdtempSync(join(tmpdir(), "relay-park-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const broker = await startBroker({
    dir: join(root, "state"),
    policyPath: join(root, "policy.json"),
    idleMs: 0,
    log: (line) => lines.push(line),
    bridge: { url, token: `hub-cred-${"t".repeat(32)}`, machine: "m1", backoff: { minMs: 20, maxMs: 100 }, parkedMs, replyTimeoutMs },
  })
  cleanups.push(() => broker.stop())
  return broker
}

async function waitFor<T>(fn: () => T, what: string, ms = 5000): Promise<NonNullable<T>> {
  const deadline = Date.now() + ms
  for (;;) {
    const value = fn()
    if (value) return value as NonNullable<T>
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`)
    await Bun.sleep(20)
  }
}

/** a bridge turned away by `refusal`; whether it links on its own once the hub takes it again */
async function recovers(refusal: Mode, then: Mode, shown: string, parkedMs: number): Promise<boolean> {
  const hub = scriptedHub(refusal)
  const lines: string[] = []
  const broker = await bridged(hub.url, parkedMs, lines)
  const parked = await waitFor(() => {
    const status = broker.bridge!.status()
    return !status.connected && status.last_error?.startsWith(shown) ? status : null
  }, shown)
  hub.set(then)
  await Bun.sleep(1000)
  expect(broker.bridge!.status()).toMatchObject({ connected: false, last_error: parked.last_error })
  hub.set("ok")
  const deadline = Date.now() + 2000
  while (!broker.bridge!.status().connected && Date.now() < deadline) await Bun.sleep(20)
  const linked = broker.bridge!.status().connected
  if (!linked) expect(hub.sockets()).toBe(1)
  expect(lines.filter((line) => line.includes("not linked to the hub"))).toHaveLength(1)
  return linked
}

test("a handshake refused unauthorized links again once the hub recovers, with no restart", async () => {
  expect(await recovers("refuse", "refuse", "the hub refused this bridge: ", 300)).toBe(true)
})

test("a bridge closed with 1008 links again once the hub recovers, keeping its revoked state while refused", async () => {
  expect(await recovers("revoke", "deny", "revoked or unauthorized: the token was revoked", 300)).toBe(true)
  expect(await recovers("revoke", "refuse", "revoked or unauthorized: the token was revoked", 300)).toBe(true)
})

test("a relink during a parked bridge's attempt gets a fresh attempt once that one is refused", async () => {
  const hub = scriptedHub("refuse")
  const broker = await bridged(hub.url, 60_000, [])
  await waitFor(() => broker.bridge!.status().last_error?.startsWith("the hub refused this bridge: "), "the refusal")
  hub.set("slow")
  broker.bridge!.relink()
  await waitFor(() => hub.hellos() === 2, "the relink's hello")
  broker.bridge!.relink()
  hub.set("ok")
  await waitFor(() => broker.bridge!.status().connected, "a fresh attempt after the refused one", 3000)
  expect(hub.sockets()).toBe(3)
})

test("a parked bridge turned away by a rollout stays parked with its refusal and keeps its cadence", async () => {
  expect(await recovers("refuse", "rollout", "the hub refused this bridge: ", 300)).toBe(true)
})

test("a relink during an attempt the hub then turns away for a rollout gets a fresh attempt at once", async () => {
  const hub = scriptedHub("refuse")
  const broker = await bridged(hub.url, 60_000, [])
  await waitFor(() => broker.bridge!.status().last_error?.startsWith("the hub refused this bridge: "), "the refusal")
  hub.set("slowroll")
  broker.bridge!.relink()
  await waitFor(() => hub.hellos() === 2, "the relink's hello")
  broker.bridge!.relink()
  hub.set("ok")
  await waitFor(() => broker.bridge!.status().connected, "a fresh attempt after the turned-away one", 3000)
  expect(hub.sockets()).toBe(3)
})

test("a relink during a handshake the hub never answers gets a fresh attempt, though the rollout status says updating", async () => {
  const hub = scriptedHub("refuse")
  const broker = await bridged(hub.url, 60_000, [], 500)
  await waitFor(() => broker.bridge!.status().last_error?.startsWith("the hub refused this bridge: "), "the refusal")
  hub.set("silent")
  hub.updating(true)
  broker.bridge!.relink()
  await waitFor(() => hub.hellos() === 2, "the relink's hello")
  broker.bridge!.relink()
  hub.set("ok")
  await waitFor(() => broker.bridge!.status().connected, "a fresh attempt after the unanswered one", 3000)
  expect(hub.sockets()).toBe(3)
})

test("a refused bridge waits its parked interval, not the backoff", async () => {
  expect(await recovers("refuse", "refuse", "the hub refused this bridge: ", 60_000)).toBe(false)
  expect(await recovers("revoke", "deny", "revoked or unauthorized: ", 60_000)).toBe(false)
})
