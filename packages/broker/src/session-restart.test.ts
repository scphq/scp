import { Database } from "bun:sqlite"
import { afterEach, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { type Claim, type EndpointView, LIMITS, PROTOCOL } from "@scp-dev/core"
import { hookProcs, procOptions } from "../../cli/src/hook-rpc"
import { hookHarnessPid, type IdentityInput, relayIdentity } from "../../cli/src/identity"
import { type HelloResult, RelayClient } from "./client"
import { startBroker } from "./server"
import { readSessionMarker } from "./sessions"
import { deadPid } from "./testing"

const sessionId = "77bdb2cf-61f4-4dfa-b905-a37fb996d9f3"
const instance = "mcp-2468ace02468ace02468ace02468ace0"
const start = "Thu-Nov-26-12:15:00-2026"
const pid = process.pid
const key = `pid:${pid}:${start}`
const parentPid = process.ppid > 1 ? process.ppid : deadPid() + 1
const parent = "Wed-Nov-25-10:00:00-2026"
const cleanups: (() => void | Promise<void>)[] = []

afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup()
})

async function setup() {
  const root = mkdtempSync(join(tmpdir(), "scp-pair-"))
  cleanups.push(() => rmSync(root, { force: true, recursive: true }))
  const dir = join(root, "state")
  let time = Date.now()
  const boot = () => startBroker({ dir, policyPath: join(root, "policy.json"), idleMs: 0, now: () => time, startOf: () => start })
  let broker = await boot()
  cleanups.push(() => broker.stop())
  const db = new Database(join(dir, "relay.db"), { readonly: true })
  cleanups.push(() => db.close())
  const row = db.query<Record<string, number | string | null>, [string]>(
    "SELECT process, session, harness_session, surface, token_hash IS NOT NULL AS token, hook_seen, connections, wake, wakers FROM endpoints WHERE id = ?",
  )
  const cwd = join(root, "project")
  const input = {
    harness: "claude",
    cwd,
    startOf: () => start,
    psTable: () =>
      new Map([
        [pid, { ppid: parentPid, start, args: "claude" }],
        [parentPid, { ppid: 1, start: parent, args: "zsh" }],
      ]),
  }
  const mcpClaim = (options: Partial<IdentityInput> = {}) =>
    relayIdentity({ ...input, fallbackHarness: "mcp", env: { CLAUDE_CODE_SESSION_ID: sessionId }, harnessPid: () => pid, ...options })
  const hookClaim = (options: Partial<IdentityInput> = {}) => {
    const env = { CLAUDE_PID: String(pid) }
    return relayIdentity({
      ...input,
      fallbackHarness: "hook",
      env,
      harnessPid: (harness) => hookHarnessPid(env, harness),
      harnessSession: sessionId,
      ...options,
    })
  }
  async function connect() {
    const client = await RelayClient.connect(broker.socket)
    cleanups.push(() => client.close())
    return client
  }
  async function mcp(claim: Claim, resume?: string, legacy = false) {
    const client = await connect()
    const fields = resume ? { resume, ...(claim.harness_session ? { harness_session: claim.harness_session } : {}) } : { claim }
    const hello = { instance, cwd, ...fields }
    const reply = legacy ? await client.request<HelloResult>("hello", { protocol: PROTOCOL, capabilities: [], ...hello }) : await client.hello(hello)
    if (!resume) {
      expect(reply.token).toBeString()
      await client.request("status", { state: "working" })
    }
    await client.request("wake", { via: "claude-inbox" })
    return { client, id: reply.endpoint!.id, token: reply.token }
  }
  async function hook(claim: Claim, name?: string) {
    const client = await connect()
    const reply = await client.hello({ transient: true, claim, ...(name ? { join: { handle: name } } : {}) })
    if (!name && claim.harness_session) await client.request("event", { kind: "stop", session_id: claim.harness_session })
    client.close()
    return reply.endpoint!
  }
  return {
    connect,
    mcp,
    hook,
    mcpClaim,
    hookClaim,
    marker: (session: string) => readSessionMarker(dir, session)?.handle,
    stored: (id: string) => row.get(id),
    advance: (seconds: number) => {
      time += seconds * 1000
    },
    restart: async () => {
      await broker.stop()
      broker = await boot()
    },
  }
}

for (const variant of ["current", "idle", "renamed", "1.8.15", "1.8.15 without session id"]) {
  test(`one endpoint and one waker survive a broker restart (${variant})`, async () => {
    const s = await setup()
    const legacy = variant.startsWith("1.")
    const claim = s.mcpClaim(variant.endsWith("without session id") ? { env: {} } : {})
    const first = await s.mcp(claim, undefined, legacy)
    const hook = await s.hook(s.hookClaim())
    expect(hook).toMatchObject({ id: first.id, wake: "claude-inbox" })
    if (variant === "renamed") {
      expect(await s.hook(s.hookClaim(), "coordinator")).toMatchObject({ id: first.id, address: "local/coordinator" })
      expect(s.marker(key)).toBe("coordinator")
    }
    expect(s.stored(first.id)).toMatchObject({
      process: key,
      session: key,
      harness_session: sessionId,
      surface: claim.harness_session ?? null,
      token: 1,
      hook_seen: expect.any(Number),
      wakers: 1,
    })
    if (variant === "idle") s.advance(LIMITS.hookIdleS + 1)
    await s.restart()
    expect(s.stored(first.id)).toMatchObject({ connections: 0, wakers: 0, session: key, token: 1 })
    const next = await s.mcp(claim, first.token!, legacy)
    expect(next.id).toBe(first.id)
    const name = s.marker(key)
    const again = await s.hook(s.hookClaim(name ? { as: name } : {}))
    expect(again).toMatchObject({ id: first.id, address: variant === "renamed" ? "local/coordinator" : hook.address, wake: "claude-inbox" })
    expect(s.stored(again.id)).toMatchObject({ connections: 1, wakers: 1 })
  })
}

test("the first hook still joins after the last socket disconnects with idle hooks before restart", async () => {
  const s = await setup()
  const claim = s.mcpClaim()
  const first = await s.mcp(claim)
  const before = await s.hook(s.hookClaim())
  expect(before).toMatchObject({ id: first.id, wake: "claude-inbox" })
  s.advance(LIMITS.hookIdleS + 1)
  first.client.close()
  const until = Date.now() + 1000
  while (s.stored(first.id)?.connections && Date.now() < until) await Bun.sleep(5)
  expect(s.stored(first.id)).toMatchObject({ connections: 0, token: 1 })
  await s.restart()
  const next = await s.mcp(claim, first.token!)
  expect(next.id).toBe(first.id)
  expect(s.stored(first.id)).toMatchObject({ process: key, harness_session: sessionId, surface: sessionId, connections: 1, wakers: 1 })
  const stored = s.stored(first.id)
  const { id, address, wake } = await s.hook(s.hookClaim())
  expect({ id, address, wake, session: stored?.session }).toEqual({ id: first.id, address: before.address, wake: "claude-inbox", session: key })
})

test("a missing process table alone leaves a separately read start time intact", async () => {
  const s = await setup()
  const first = await s.mcp(s.mcpClaim())
  const claim = s.hookClaim({ psTable: () => undefined })
  expect(claim).toMatchObject({ process: key, session: key, harness_session: sessionId })
  expect(claim.lineage).toBeUndefined()
  expect(await s.hook(claim)).toMatchObject({ id: first.id, wake: "claude-inbox" })
})

const missing = { psTable: () => undefined, startOf: () => undefined }

// An empty process snapshot supplies only a bare PID, which cannot prove a match.
test.todo("a hook missing both start time and table still finds its idle session without a restart", async () => {
  const s = await setup()
  const first = await s.mcp(s.mcpClaim())
  expect((await s.hook(s.hookClaim())).id).toBe(first.id)
  s.advance(LIMITS.hookOnlineS + 1)
  const env = { CLAUDE_PID: String(pid) }
  const ppid = deadPid()
  const procs = hookProcs(ppid, env, new Map(), { ppid: pid, comm: "sh" })
  const claim = s.hookClaim(procOptions({ args: ["claude"], payload: { session_id: sessionId }, env, ppid, procs, origin: 0, ends: 5000 }))
  expect(claim).toMatchObject({ process: `pid:${pid}`, session: `pid:${pid}`, harness_session: sessionId })
  expect(claim.lineage).toBeUndefined()
  const { id, address, wake } = await s.hook(claim)
  expect({ id, address, wake }).toEqual({ id: first.id, address: `local/${claim.handle}`, wake: "claude-inbox" })
})

test("a bare tool key cannot identify a named hook with a full key", async () => {
  const s = await setup()
  const claim = s.mcpClaim(missing)
  const first = await s.mcp(claim, undefined, true)
  const addressed = await s.hook(s.hookClaim(), "coordinator")
  expect((await s.hook(s.hookClaim({ as: "coordinator" }))).id).toBe(addressed.id)
  s.advance(LIMITS.hookIdleS + 1)
  await s.restart()
  const next = await s.mcp(claim, first.token!, true)
  const hook = await s.hook(s.hookClaim({ as: "coordinator" }))
  expect(hook).toMatchObject({ id: addressed.id, wake: null })
  expect(await next.client.request<EndpointView>("whoami")).toMatchObject({ id: first.id, wake: "claude-inbox" })
})

test("a split session keeps its addressed name and reunites with its waker", async () => {
  const s = await setup()
  const claim = s.mcpClaim()
  const first = await s.mcp(claim, undefined, true)
  first.client.close()
  const until = Date.now() + 1000
  while (s.stored(first.id)?.connections && Date.now() < until) await Bun.sleep(5)
  expect(s.stored(first.id)?.session).toBeNull()
  const addressed = await s.hook({ handle: "coordinator", harness: "claude-code", session: key }, "coordinator")
  expect(addressed.id).not.toBe(first.id)
  await s.restart()
  const next = await s.mcp(claim, first.token!, true)
  expect(next.id).toBe(first.id)
  const hook = await s.hook(s.hookClaim({ as: "coordinator" }))
  const shell = await (await s.connect()).hello({ observe: true, self: [key], lineage: [key] })
  expect(shell.endpoint?.id).toBe(addressed.id)
  const tool = await next.client.request<EndpointView>("whoami")
  expect({ id: tool.id, hook: hook.id, address: hook.address, wake: hook.wake }).toEqual({
    id: addressed.id,
    hook: addressed.id,
    address: "local/coordinator",
    wake: "claude-inbox",
  })
})

// Placement under a former child needs a separate lineage change.
test.todo("a child on the new lineage cannot displace the named endpoint of a returning session", async () => {
  const s = await setup()
  const claim = s.mcpClaim(missing)
  const first = await s.mcp(claim)
  const previous = deadPid()
  const old = s.hookClaim({ harnessPid: () => previous, psTable: () => undefined })
  const original = await s.hook(old)
  const named = await s.hook(old, "coordinator")
  expect(named.id).toBe(original.id)
  expect(s.stored(named.id)).toMatchObject({ harness_session: sessionId })
  const ancestor = `pid:${parentPid}:${parent}`
  const child = await s.hook({ harness: "codex", handle: "codex-tmp", process: ancestor, session: ancestor, lineage: [ancestor, old.process] })
  expect(child.parent).toBe(named.address)
  s.advance(LIMITS.hookIdleS + 1)
  await s.restart()
  await s.mcp(claim, first.token!)
  expect(s.marker(key)).toBeUndefined()
  const current = s.hookClaim()
  expect(current.lineage).toEqual([key, ancestor])
  const { id, address, parent: placed, wake } = await s.hook(current)
  expect({ id, address, placed, wake }).toEqual({ id: named.id, address: named.address, placed: null, wake: "claude-inbox" })
})
