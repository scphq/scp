import { Database } from "bun:sqlite"
import { afterEach, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { createConnection } from "node:net"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { createInterface } from "node:readline"
import { type EndpointRow, type EndpointView, type Envelope, type JudgeClient, LIMITS, LOCAL_ADDRESSES, PROTOCOL, type SendResult } from "@scp-dev/core"
import { type Hello, type HelloResult, RelayClient } from "./client"
import { startBroker } from "./server"
import { readSessionMarker } from "./sessions"

const processKey = `pid:${process.pid}:fixture`
const session = "env:team"
const tool = { handle: "tool", harness: "claude-code", process: processKey }
const hook = { ...tool, handle: "coordinator", session }
const wake = { via: "claude-inbox" }
const cleanups: (() => void | Promise<void>)[] = []
afterEach(async () => {
  for (const cleanup of cleanups.splice(0).reverse()) await cleanup()
})

async function until(done: () => boolean) {
  const end = Date.now() + 2000
  while (!done() && Date.now() < end) await Bun.sleep(5)
  expect(done()).toBe(true)
}

async function setup(judge?: JudgeClient) {
  const root = mkdtempSync(join(tmpdir(), "scp-wake-"))
  cleanups.push(() => rmSync(root, { force: true, recursive: true }))
  const dir = join(root, "state")
  const policyPath = join(root, "policy.json")
  const clock = { now: Date.now() }
  const boot = () =>
    startBroker({
      dir,
      policyPath,
      idleMs: 0,
      log: () => {},
      now: () => clock.now,
      startOf: () => "fixture",
      ...(judge && { env: { TEST_KEY: "test" }, judgeClient: () => judge }),
    })
  let broker = await boot()
  cleanups.push(() => broker.stop())
  const db = new Database(join(dir, "relay.db"))
  cleanups.push(() => db.close())
  const row = (id: string) => db.query<EndpointRow, [string]>("SELECT * FROM endpoints WHERE id = ?").get(id)!
  const merges = () => db.query("SELECT endpoint, ref, detail FROM audit WHERE event = 'merge'").all()
  async function connect() {
    const client = await RelayClient.connect(broker.socket)
    cleanups.push(() => client.close())
    return client
  }
  async function hello(params: Hello) {
    const client = await connect()
    const result = await client.hello(params)
    return { client, id: result.endpoint!.id, ...result }
  }
  return {
    hello,
    connect,
    db,
    row,
    clock,
    merges,
    policyPath,
    get socket() {
      return broker.socket
    },
    marker: () => readSessionMarker(dir, session),
    get core() {
      return broker.core
    },
    get judge() {
      return broker.judge
    },
    stop: () => broker.stop(),
    boot: async () => {
      broker = await boot()
    },
  }
}

async function judging(hold = false) {
  const entered = Promise.withResolvers<void>()
  const proceed = Promise.withResolvers<void>()
  const s = await setup({
    async judge() {
      entered.resolve()
      await proceed.promise
      if (hold) {
        hold = false
        return { text: JSON.stringify({ verdict: "hold", categories: ["private"], reason: "review", redactions: [] }) }
      }
      return { text: JSON.stringify({ verdict: "pass", categories: [], reason: "ok", redactions: [] }) }
    },
  })
  cleanups.push(proceed.resolve)
  const judge = { mode: "enforce", boundaries: [{}], model: { id: "openai/test-judge", key_env: "TEST_KEY" } }
  await Bun.write(s.policyPath, JSON.stringify({ rules: [], judge }))
  const peer = await s.hello({ claim: { handle: "peer", harness: "codex" } })
  return { s, peer, entered: entered.promise, proceed: proceed.resolve }
}

test("a local Objectives ask keeps its target split through review, hold and registration", async () => {
  for (const outcome of ["answer", "expire", "refuse"]) {
    const { s, entered, proceed } = await judging(true)
    const a = await s.hello({ claim: tool })
    const b = s.core.joinSession(hook, hook.handle)
    const { client: asker } = await s.hello({ human: true, tty: true })
    const { client: reviewer } = await s.hello({ human: true, tty: true })
    const agent = outcome === "refuse" ? b.address : a.endpoint!.address
    await asker.request("obj_space_create", { slug: "work", key: "WORK" })
    await asker.request("obj_space_member", { space: "work", principal: agent, role: "member" })
    await asker.request("obj_create", { space: "work", kind: "issue", title: "work", agent })
    const repair = () => s.hello({ claim: hook, transient: true })
    const split = async (stage: string) => {
      expect((await repair()).id).toBe(b.id)
      expect(s.merges(), stage).toEqual([])
    }
    const asking = asker.request<{ ask: { id: string }; held: boolean }>("obj_ask", { item: "WORK-1", text: "status?" })
    await entered
    await reviewer.request("obj_update", { item: "WORK-1", set: { state: "done" } })
    await repair()
    const duringReview = s.merges()
    proceed()
    const asked = await asking
    expect(duringReview, "under review").toEqual([])
    expect(asked.held).toBe(true)
    const row = s.db.query("SELECT id, origin, from_ep, params FROM judge_holds").get() as { id: string; origin: string; from_ep: string; params: string }
    const key = `hold:${row.id}`
    const side = s.core.objState(key)!
    s.core.objState(key, "{")
    await split("held by origin")
    s.core.objState(key, side)
    s.db.exec("UPDATE judge_holds SET origin = '{'")
    await split("held by side record")
    s.db.query("UPDATE judge_holds SET origin = ?, state = 'releasing'").run(row.origin)
    await split("releasing")
    s.db.exec("UPDATE judge_holds SET state = 'held'")
    if (outcome === "refuse") {
      await reviewer.request("hold_refuse", { id: row.id, reason: "declined" })
      s.core.objState(key, side)
    } else {
      if (outcome === "expire") {
        // A duplicate release registers after the judge marks the hold released.
        s.core.send(row.from_ep, JSON.parse(row.params), { objectives: true })
        const release = s.judge.release.bind(s.judge)
        s.judge.release = async (...args) => {
          const result = await release(...args)
          expect(result.duplicate).toBe(true)
          await split("awaiting registration")
          return result
        }
      }
      const sent = await reviewer.request<SendResult>("hold_release", { id: row.id })
      expect(s.db.query("SELECT message, comment, target FROM obj_asks").all()).toEqual([{ message: sent.id, comment: asked.ask.id, target: a.id }])
      await split("registered")
      if (outcome === "answer") {
        await a.client.request("send", { to: "local/", kind: "reply", reply_to: sent.id, body: "done" })
        expect(s.db.query("SELECT reply_to FROM obj_comments WHERE kind = 'answer'").all()).toEqual([{ reply_to: asked.ask.id }])
      } else s.clock.now += 7 * 86_400_000 + 1
    }
    await repair()
    expect(s.merges(), outcome).toEqual([expect.objectContaining({ endpoint: b.id })])
    expect(await a.client.request("whoami")).toMatchObject({ id: b.id })
    await s.stop()
  }
})

test("a hook cannot repair onto a tool draining a pending reply after EOF", async () => {
  const { s, entered, proceed } = await judging()
  const socket = createConnection(s.socket)
  cleanups.push(() => {
    socket.destroy()
  })
  const lines = createInterface({ input: socket })[Symbol.asyncIterator]()
  const read = async () => JSON.parse((await lines.next()).value!)
  const write = (id: number, method: string, params: object) => socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`)
  write(1, "hello", { protocol: PROTOCOL, capabilities: [LOCAL_ADDRESSES], claim: tool, instance: "mcp" })
  const { endpoint, token } = (await read()).result as HelloResult
  const a = endpoint!.id
  write(2, "wake", wake)
  expect((await read()).id).toBe(2)
  const b = s.core.joinSession(hook, hook.handle)
  write(3, "send", { to: "peer", body: "question" })
  await entered
  write(4, "inbox", { wait_s: 30 })
  socket.end()
  // EOF wakes the inbox while the judge still holds the send.
  expect(await read()).toMatchObject({ id: 4, result: { messages: [] } })
  expect(s.row(a)).toMatchObject({ connections: 1, wakers: 1 })
  expect((await s.hello({ claim: hook, transient: true })).id).toBe(b.id)
  expect(s.merges()).toEqual([])
  proceed()
  expect(await read()).toMatchObject({ id: 3, result: { deliveries: [{ address: "local/peer" }] } })
  await until(() => !s.row(a).connections)
  expect(s.row(a)).toMatchObject({ handle: "tool", wakers: 0, wake: null })
  expect(s.row(b.id)).toMatchObject({ connections: 0, wakers: 0, wake: null, token_hash: null })
  expect((await s.hello({ resume: token! })).id).toBe(b.id)
})

test("a judged ask follows the sender repaired during the verdict", async () => {
  const { s, peer, entered, proceed } = await judging()
  const a = await s.hello({ claim: tool })
  const b = s.core.joinSession(hook, hook.handle)
  const asking = a.client.request("ask", { to: "peer", body: "question", wait_s: 3 })
  const incoming = peer.client.request<{ messages: Envelope[] }>("inbox", { wait_s: 2 })
  await entered
  expect((await s.hello({ claim: hook, transient: true })).id).toBe(b.id)
  proceed()
  const [message] = (await incoming).messages
  expect(message?.from).toMatchObject({ endpoint: b.id, address: b.address })
  const sent = await peer.client.request<SendResult>("send", { to: "tool", kind: "reply", body: "answer", reply_to: message!.id })
  expect(await asking).toMatchObject({ id: message!.id, reply: { id: sent.id } })
})

test("a failed repair leaves a pending verdict with its original sender", async () => {
  const { s, peer, entered, proceed } = await judging()
  const a = await s.hello({ claim: tool })
  s.core.joinSession(hook, hook.handle)
  const sending = a.client.request<SendResult>("send", { to: "peer", body: "question" })
  await entered
  s.db.exec("CREATE TRIGGER reject_merge BEFORE INSERT ON audit WHEN NEW.event='merge' BEGIN SELECT RAISE(ABORT,'late'); END")
  await expect(s.hello({ claim: hook, transient: true })).rejects.toThrow("internal error")
  proceed()
  const sent = await sending
  expect(s.core.inbox(peer.id)[0]).toMatchObject({ id: sent.id, from: { endpoint: a.id, address: "local/tool" } })
})

test("ask and ask_wait report the repaired recipient ending without a reply", async () => {
  const s = await setup()
  const a = await s.hello({ claim: tool })
  const peer = await s.hello({ claim: { handle: "peer", harness: "codex" } })
  const b = s.core.joinSession(hook, hook.handle)
  const asking = peer.client.request("ask", { to: "tool", body: "question", wait_s: 2 })
  const { messages } = await a.client.request<{ messages: Envelope[] }>("inbox", { wait_s: 1 })
  const id = messages[0]!.id
  const waiting = peer.client.request("ask_wait", { id, wait_s: 2 })
  await peer.client.request("whoami")
  const owner = await s.hello({ claim: hook, transient: true })
  expect(owner.id).toBe(b.id)
  await owner.client.request("event", { kind: "session_end" })
  a.client.close()
  await until(() => !s.row(b.id).connections)
  const ended = { id, pending: true, ended: [{ address: b.address, state: null }] }
  expect(await waiting).toMatchObject(ended)
  expect(await asking).toMatchObject(ended)
})

test("drain differs from EOF", async () => {
  const state = await setup()
  const { hello, row, clock, stop, boot } = state
  const a = await hello({ claim: { ...tool, session } })
  await a.client.request("wake", wake)
  await hello({ claim: hook, transient: true })
  clock.now += (LIMITS.hookIdleS + 1) * 1000
  const waiting = a.client.request("inbox", { offer: true, wait_s: 30 }).catch(() => "closed")
  await a.client.request("whoami")
  await stop()
  expect(await waiting).toBe("closed")
  expect(row(a.id)).toMatchObject({ session, session_key: session, connections: 1, wakers: 1 })
  await boot()
  expect(row(a.id)).toMatchObject({
    session,
    connections: 0,
    wakers: 0,
    waker_left: clock.now,
    hook_seen: clock.now - (LIMITS.hookIdleS - LIMITS.restartGraceS) * 1000,
  })
  const next = await hello({ resume: a.token! })
  await next.client.request("wake", wake)
  clock.now += (LIMITS.restartGraceS + 1) * 1000
  next.client.close()
  await until(() => row(a.id).connections === 0)
  expect(row(a.id)).toMatchObject({ session: null, session_key: session, wakers: 0, wake: null })
  await stop()
  state.db.query("UPDATE endpoints SET connections=2,wakers=1,hook_seen=NULL WHERE id=?").run(a.id)
  await boot()
  expect(row(a.id)).toMatchObject({ session: null, session_key: session, connections: 0, wakers: 0, waker_left: clock.now })
  expect(state.core.whoami(a.id).presence).toBe("idle")
})

test("resume restores only an unoccupied key", async () => {
  const s = await setup()
  const a = await s.hello({ claim: { ...tool, session } })
  const token_hash = s.row(a.id).token_hash
  a.client.close()
  await until(() => !s.row(a.id).connections)
  const resume = (fields: Hello = {}) => s.hello({ resume: a.token!, ...fields })
  for (const [invalid, code] of [
    [{ process: "pid:bad" }, "invalid_params"],
    [{ session: "s".repeat(129) }, "too_large"],
    [{ harness_session: "not valid" }, "invalid_params"],
    [{ session: `ghp_${"a1B2".repeat(9)}` }, "secret_refused"],
  ] as const)
    await expect(resume(invalid)).rejects.toMatchObject({ code })
  expect(s.row(a.id).connections).toBe(0)
  for (const fields of [{ session: "sub:child:one" }, { session: "other", process: "pid:42:other" }]) {
    const current = await resume(fields)
    expect(current.token).toBeUndefined()
    expect(s.row(a.id)).toMatchObject({ session: null, session_key: session, process: processKey, token_hash })
    current.client.close()
    await until(() => !s.row(a.id).connections)
  }
  const legacy = await resume()
  expect(s.row(a.id)).toMatchObject({ session, session_key: session, token_hash })
  const live = await resume({ session: "live" })
  expect(s.row(a.id).session).toBe(session)
  live.client.close()
  legacy.client.close()
  await until(() => !s.row(a.id).connections)
  const updated = await resume({ session: "new", process: processKey })
  expect(s.row(a.id)).toMatchObject({ session: "new", session_key: "new", token_hash })
  updated.client.close()
  await until(() => !s.row(a.id).connections)
  const holder = await s.hello({ claim: { handle: "another", harness: "codex", session: "new" } })
  expect((await resume()).id).toBe(a.id)
  expect(s.row(a.id)).toMatchObject({ session: null, session_key: "new", token_hash })
  expect(s.row(holder.id).session).toBe("new")
  const other = await s.hello({ claim: { handle: "other", harness: "codex" } })
  await s.hello({ resume: other.token!, process: processKey })
  expect(s.row(other.id)).toMatchObject({ session: null, session_key: null, process: null })
  const sub = await s.hello({ claim: { ...tool, handle: "child", session: "sub:test:one" } })
  await s.hello({ resume: sub.token!, session: "wrong" })
  expect(s.row(sub.id)).toMatchObject({ session: "sub:test:one", session_key: null })
  const leaving = await setup()
  const old = await leaving.hello({ claim: { ...tool, session } })
  old.client.close()
  await until(() => !leaving.row(old.id).connections)
  const terminal = await leaving.hello({ human: true, tty: true })
  await terminal.client.request("leave", { endpoint: "tool" })
  expect(leaving.marker()).toEqual({ joined: false, handle: "tool" })
  expect(leaving.row(old.id).session_key).toBeNull()
})

test("resume clears only duplicate local memory of the restored key in the same harness", async () => {
  const s = await setup()
  const a = await s.hello({ claim: { ...tool, session } })
  a.client.close()
  await until(() => !s.row(a.id).connections)
  const other = await s.hello({ claim: { handle: "other", harness: tool.harness, session: "unrelated" } })
  const remote = await s.hello({ claim: { handle: "remote", harness: tool.harness } })
  const codex = await s.hello({ claim: { handle: "codex", harness: "codex" } })
  s.db.query("UPDATE endpoints SET remote = 'desk/remote' WHERE id = ?").run(remote.id)
  s.db.query("UPDATE endpoints SET session_key = ? WHERE id IN (?,?,?)").run(session, other.id, remote.id, codex.id)
  expect((await s.hello({ resume: a.token! })).id).toBe(a.id)
  expect(s.row(a.id)).toMatchObject({ session, session_key: session })
  expect(s.row(other.id)).toMatchObject({ session: "unrelated", session_key: null })
  for (const id of [remote.id, codex.id]) expect(s.row(id).session_key).toBe(session)
})

test("restoring a key on resume retains the remembered hook for repair", async () => {
  const s = await setup()
  const a = await s.hello({ claim: tool })
  const b = s.core.joinSession(hook, hook.handle)
  const stale = s.core.claim({ handle: "stale", harness: tool.harness }).endpoint.id
  s.db.query("UPDATE endpoints SET session = NULL WHERE id = ?").run(b.id)
  s.db.query("UPDATE endpoints SET session_key = ? WHERE id = ?").run(session, stale)
  expect(s.row(b.id)).toMatchObject({ session: null, session_key: session })
  expect((await s.hello({ resume: a.token!, session })).id).toBe(b.id)
  expect(s.row(b.id)).toMatchObject({ session, session_key: session })
  expect(s.row(stale).session_key).toBeNull()
})

test("a vetoed resume keeps the split and the next claim on the hook endpoint", async () => {
  const s = await setup()
  const a = await s.hello({ claim: tool })
  const b = s.core.joinSession(hook, hook.handle)
  await a.client.rulesSet({ in: ["tree:children"] })
  s.core.rulesSet({ kind: "endpoint", id: b.id, auth: "session" }, { in: ["tree:parent"] })
  s.db.query("UPDATE endpoints SET session = NULL WHERE id = ?").run(b.id)
  const resumed = await s.hello({ resume: a.token!, session })
  expect(resumed.id).toBe(a.id)
  expect(s.row(a.id).session).toBeNull()
  expect(s.row(b.id)).toMatchObject({ session, session_key: session, token_hash: null })
  await resumed.client.request("wake", wake)
  const terminal = await s.hello({ human: true, tty: true })
  const { endpoints } = await terminal.client.request<{ endpoints: EndpointView[] }>("list", { all: true })
  expect(endpoints.find((view) => view.id === b.id)).toMatchObject({ wake_note: "split", wake_on: a.endpoint!.address })
  expect((await s.hello({ claim: { ...hook, handle: "other" }, transient: true })).id).toBe(b.id)
  expect(s.merges()).toEqual([])
})

test("repair checks the policy file before the first resume after restart", async () => {
  const s = await setup()
  const a = await s.hello({ claim: tool })
  const b = s.core.joinSession(hook, hook.handle)
  await s.stop()
  await Bun.write(s.policyPath, JSON.stringify({ rules: [{ match: "ep:tool", send_to: ["kind:human"] }] }))
  await s.boot()
  expect((await s.hello({ resume: a.token! })).id).toBe(a.id)
  expect(s.merges()).toEqual([])
  expect(s.row(b.id).token_hash).toBeNull()
})

test("owning hooks check policy changes before an event or claim can repair a split", async () => {
  const s = await setup()
  const owner = await s.hello({ claim: hook, transient: true })
  const a = s.core.claim(tool)
  await Bun.write(s.policyPath, JSON.stringify({ rules: [{ match: "ep:coordinator", scope: "tree" }] }))
  await owner.client.request("event", { kind: "stop" })
  expect(s.merges()).toEqual([])
  await Bun.write(s.policyPath, JSON.stringify({ rules: [] }))
  await s.hello({ claim: hook, transient: true })
  expect(s.merges()).toHaveLength(1)
  expect((await s.hello({ resume: a.token! })).id).toBe(owner.id)
})

test("fleet watchers see the former address go offline only if visible at repair", async () => {
  const s = await setup()
  const a = await s.hello({ claim: tool })
  const b = s.core.joinSession(hook, hook.handle)
  const watch = async (params: Hello) => {
    const { client } = await s.hello(params)
    const events: Record<string, unknown>[] = []
    client.onNotification((method, value) => method === "fleet" && events.push(value as Record<string, unknown>))
    const { endpoints } = await client.request<{ endpoints: EndpointView[] }>("watch")
    return { client, events, visible: endpoints.some((view) => view.id === a.id) }
  }
  const terminal = await watch({ human: true, tty: true })
  const peer = await watch({ claim: { handle: "peer", harness: "codex" } })
  const restricted = await watch({ human: true, tty: false })
  expect([terminal.visible, peer.visible, restricted.visible]).toEqual([true, true, true])
  await a.client.rulesSet({ in: ["ep:peer"] })
  const hidden = await watch({ human: true, tty: false })
  expect(hidden.visible).toBe(false)
  await s.hello({ claim: hook, transient: true })
  for (const { client, events } of [terminal, peer, restricted, hidden]) {
    await client.request("whoami")
    const visible = client === terminal.client || client === peer.client
    expect(events.filter((event) => event.endpoint === "local/tool")).toEqual(
      visible ? [expect.objectContaining({ type: "presence", presence: "offline" })] : [],
    )
    if (visible) expect(events).toContainEqual(expect.objectContaining({ type: "presence", endpoint: b.address, presence: "online" }))
  }
})

test("exact alias lineage treats a null subagent as absent and rejects false", async () => {
  const s = await setup()
  await s.hello({ claim: tool })
  const b = s.core.joinSession(hook, hook.handle)
  await s.hello({ claim: hook, transient: true })
  const shell = async (subagent: null | false) => {
    const client = await s.connect()
    return client.request<HelloResult>("hello", {
      protocol: PROTOCOL,
      self: [processKey],
      claim: { handle: "tool", exact: true, harness: "cli", lineage: [processKey], subagent },
    })
  }
  const bound = await shell(null)
  expect(bound.endpoint?.id).toBe(b.id)
  expect(bound.token).toBeUndefined()
  await expect(shell(false)).rejects.toMatchObject({ code: "invalid_params" })
  expect(s.row(b.id).connections).toBe(1)
})

test("owning calls converge on B once", async () => {
  for (const trigger of ["resume", "claim", "remembered", "legacy", "hook", "join", "race", "supersede"]) {
    const s = await setup()
    const a = await s.hello({ claim: { ...tool, harness_session: "one" }, instance: "older" })
    await a.client.request("wake", wake)
    const b = s.core.joinSession(hook, hook.handle)
    const original = s.row(a.id).token_hash
    const claim = { ...hook, handle: "wanted", harness_session: "one" }
    const owning = () => s.hello({ claim, transient: true })
    if (trigger === "resume") {
      const current = await s.hello({ resume: a.token! })
      expect(current.token).toBeUndefined()
      expect(current.id).toBe(b.id)
      expect(s.row(b.id)).toMatchObject({ connections: 2, wakers: 1, token_hash: original })
    } else if (trigger === "remembered") {
      s.clock.now += (LIMITS.hookIdleS + 1) * 1000
      s.db.query("UPDATE endpoints SET session = NULL WHERE id = ?").run(b.id)
      const current = await s.hello({ claim: hook, instance: "new" })
      expect(current.endpoint).toMatchObject({ id: b.id, address: b.address })
      expect(s.row(b.id)).toMatchObject({ session, session_key: session, connections: 2, wakers: 1 })
    } else if (trigger === "claim" || trigger === "legacy" || trigger === "supersede") {
      if (trigger !== "supersede") {
        a.client.close()
        await until(() => !s.row(a.id).connections)
      }
      await expect(s.hello({ claim })).rejects.toMatchObject({ code: "superseded" })
      expect(s.merges()).toHaveLength(0)
      const current = await s.hello(trigger === "legacy" ? { claim: { ...hook, handle: "wanted" } } : { claim, instance: "newer" })
      expect(current.token).toBeString()
      expect(current.endpoint).toMatchObject({ id: b.id, address: "local/coordinator" })
      expect(s.row(b.id).token_hash).not.toBe(original)
      await expect(s.hello({ resume: a.token! })).rejects.toMatchObject({ code: "unauthorized" })
      if (trigger === "supersede") {
        await until(() => a.client.closed)
        await expect(s.hello({ resume: current.token!, instance: "older" })).rejects.toMatchObject({ code: "superseded" })
      }
      expect((await s.hello({ resume: current.token! })).id).toBe(b.id)
    } else {
      if (trigger === "race") {
        const results = await Promise.all([owning(), owning()])
        expect(results.map((r) => r.id)).toEqual([b.id, b.id])
      } else if (trigger === "join") {
        await expect(s.hello({ claim, transient: true, join: { handle: "bad name" } })).rejects.toMatchObject({ code: "invalid_params" })
        expect(s.merges()).toHaveLength(0)
        expect((await s.hello({ claim, transient: true, join: { handle: "named" } })).endpoint?.address).toBe("local/named")
      } else expect((await owning()).id).toBe(b.id)
      expect(await a.client.request("whoami")).toMatchObject({ id: b.id, wake: wake.via })
      expect(s.row(b.id)).toMatchObject({ connections: 1, wakers: 1, token_hash: original })
    }
    const name = trigger === "join" ? "named" : "coordinator"
    expect(s.marker()).toEqual({ joined: true, handle: name })
    expect(s.merges()).toEqual([{ endpoint: b.id, ref: null, detail: JSON.stringify({ from: "local/tool", to: `local/${name}`, reason: "session" }) }])
    await s.stop()
  }

  const rollback = await setup()
  const toolClient = await rollback.hello({ claim: tool })
  await toolClient.client.request("wake", wake)
  rollback.core.joinSession(hook, hook.handle)
  rollback.db.exec("CREATE TRIGGER reject_merge BEFORE INSERT ON audit WHEN NEW.event='merge' BEGIN SELECT RAISE(ABORT,'late'); END")
  await expect(rollback.hello({ claim: hook, transient: true })).rejects.toThrow("internal error")
  expect(await toolClient.client.request("whoami")).toMatchObject({ id: toolClient.id, wake: wake.via })
  expect(rollback.marker()).toBeUndefined()
  expect(rollback.merges()).toHaveLength(0)
  await rollback.stop()

  for (const variant of ["event", "foreign", "agent", "end", "conflict"]) {
    const s = await setup()
    const owner = await s.hello({ claim: hook, transient: true })
    const source = variant === "foreign" ? await s.hello({ claim: { ...hook, process: "pid:1:other" }, transient: true }) : owner
    if (variant === "conflict") await owner.client.request("event", { kind: "stop", session_id: "previous" })
    const a = s.core.claim({ ...tool, harness_session: "one" }, { instance: "test" })
    const token = s.row(a.endpoint.id).token_hash
    await source.client.request("event", {
      kind: variant === "end" ? "session_end" : "stop",
      session_id: "one",
      ...(variant === "agent" ? { agent: "sub" } : {}),
    })
    expect(s.merges().length, variant).toBe(variant === "event" ? 1 : 0)
    if (variant === "event") expect(s.row(owner.id)).toMatchObject({ token_hash: token, harness_session: "one" })
    await s.stop()
  }
})

test("inconsistent resume hints leave a split intact", async () => {
  const s = await setup()
  const a = await s.hello({ claim: { ...tool, harness_session: "one" }, instance: "tool" })
  const b = s.core.joinSession(hook, hook.handle)
  for (const hints of [{ process: "pid:123" }, { process: "pid:123:other" }, { session: "sub:test:one" }, { harness_session: "two" }]) {
    const resumed = await s.hello({ resume: a.token!, ...hints })
    expect(resumed.id).toBe(a.id)
    resumed.client.close()
    await until(() => s.row(a.id).connections === 1)
  }
  expect(s.row(a.id).process).toBe(processKey)
  expect(s.row(b.id).token_hash).toBeNull()
  expect(s.merges()).toEqual([])
  expect((await s.hello({ resume: a.token!, process: processKey, session, harness_session: "one" })).id).toBe(b.id)
})

test("a pending stop follows its worker across repair", async () => {
  const s = await setup()
  const a = await s.hello({ claim: tool })
  const grant = s.core.grant({ kind: "endpoint", auth: "session", id: a.id }, { name: "worker", spawn: true })
  const worker = await s.hello({ claim: { handle: "worker", harness: "codex", grant: grant.token } })
  const b = s.core.joinSession(hook, hook.handle)
  const waiting = a.client.request<{ messages: Envelope[] }>("stop_wait", { wait_s: 3 })
  await a.client.request("whoami")
  expect((await s.hello({ claim: hook, transient: true })).id).toBe(b.id)
  const sent = await worker.client.request<SendResult>("send", { to: "coordinator", body: "done" })
  expect((await waiting).messages.map((m) => m.id)).toEqual([sent.id])
})

test("a live waiter follows its socket", async () => {
  for (const method of ["offer", "inject", "ask", "deadline"]) {
    const s = await setup()
    const a = await s.hello({ claim: tool })
    const second = await s.hello({ resume: a.token! })
    const lineage = await s.hello({ observe: true, self: [processKey], lineage: [processKey] })
    expect(lineage.id).toBe(a.id)
    for (const c of [a, second, lineage]) await c.client.request("wake", wake)
    const peer = await s.hello({ claim: { handle: "peer", harness: "codex" } })
    const b = s.core.joinSession(hook, hook.handle)
    const wait =
      method === "ask"
        ? a.client.request("ask", { to: "peer", body: "question", wait_s: 3 })
        : a.client.request(method === "inject" ? "inject" : "inbox", { offer: true, wait_s: method === "deadline" ? 1 : 3 })
    await a.client.request("whoami")
    if (method === "deadline") await Bun.sleep(600)
    const owner = await s.hello({ claim: hook, transient: true })
    expect(owner.id).toBe(b.id)
    if (method === "deadline") expect(await Promise.race([wait, Bun.sleep(850)])).toMatchObject({ messages: [] })
    for (const c of [a, second, lineage]) expect(await c.client.request("whoami")).toMatchObject({ id: b.id })
    expect(s.row(b.id)).toMatchObject({ connections: 2, wakers: 3 })
    expect(s.row(a.id)).toMatchObject({ connections: 0, wakers: 0 })
    if (method === "ask") {
      const { messages } = await peer.client.request<{ messages: Envelope[] }>("inbox")
      expect(messages).toHaveLength(1)
      expect(messages[0]!.from.address).toBe("local/coordinator")
      const sent = await peer.client.request<SendResult>("send", { to: "tool", kind: "reply", body: "answer", reply_to: messages[0]!.id })
      expect(await wait).toMatchObject({ reply: { id: sent.id } })
    } else if (method !== "deadline") {
      const sent = await peer.client.request<SendResult>("send", { to: "coordinator", body: method })
      const page = (await wait) as { hold: string; messages: Envelope[] }
      expect(page.messages.map((m) => m.id)).toEqual([sent.id])
      expect(await a.client.request("injected", { seqs: [page.messages[0]!.seq], hold: page.hold })).toEqual({ injected: 1 })
      expect(await a.client.request("inbox", { offer: true })).toMatchObject({ messages: [] })
    }
    second.client.close()
    lineage.client.close()
    await until(() => s.row(b.id).wakers === 1)
    expect(s.row(b.id).connections).toBe(1)
    await s.stop()
    await s.boot()
    const resumed = await s.hello({ resume: a.token! })
    expect(resumed.id).toBe(b.id)
    await resumed.client.request("wake", wake)
    expect(s.row(b.id)).toMatchObject({ connections: 1, wakers: 1 })
    await s.stop()
  }
})

test("wake notes respect the reader", async () => {
  const s = await setup()
  const a = await s.hello({ claim: tool })
  const b = s.core.joinSession(hook, hook.handle)
  const solo = s.core.joinSession({ handle: "solo", harness: "claude-code", session: "solo", process: "pid:1:fixture" })
  const terminal = await s.hello({ human: true, tty: true })
  const restricted = await s.hello({ human: true, tty: false })
  const legacy = await s.connect()
  await legacy.request<HelloResult>("hello", { protocol: PROTOCOL, capabilities: [], human: true, tty: true })
  const read = async (client: RelayClient) => {
    const { endpoints } = await client.request<{ endpoints: EndpointView[] }>("list", { all: true })
    const peers = await client.peers({ all: true })
    return [endpoints, peers] as const
  }
  expect((await read(terminal.client))[0].find((r) => r.id === b.id)).not.toHaveProperty("wake_note")
  await a.client.request("wake", wake)
  for (const [reader, prefix] of [
    [terminal.client, "local"],
    [legacy, "me"],
  ] as const) {
    const visible = await read(reader)
    for (const views of visible) {
      expect(views.find((r) => r.address === `${prefix}/coordinator`)).toMatchObject({ wake_note: "split", wake_on: `${prefix}/tool` })
      expect(views.find((r) => r.address === `${prefix}/solo`)).toMatchObject({ wake_note: "no_tool_surface" })
    }
    expect(visible[0].find((r) => r.id === b.id)?.wake).toBeNull()
    expect(visible[1].find((r) => r.address.endsWith("/coordinator"))?.reason).toBeString()
    for (const raw of [session, processKey, a.token!, s.row(a.id).token_hash!]) expect(JSON.stringify(visible)).not.toContain(raw)
  }
  expect(JSON.stringify(s.core.snapshot({ all: true }))).not.toContain("wake_note")
  expect(JSON.stringify(s.core.list({ all: true }))).not.toContain("wake_on")
  expect(s.core.whoami(b.id)).not.toHaveProperty("wake_note")
  expect((await read(a.client))[1]).toContainEqual(expect.objectContaining({ address: b.address, wake_on: "local/tool" }))
  await a.client.rulesSet({ in: ["tree:children"] })
  const other = await s.hello({ claim: { handle: "other", harness: "codex" } })
  for (const reader of [restricted, other]) {
    for (const views of await read(reader.client)) {
      expect(views.some((r) => r.address === "local/tool")).toBe(false)
      const note = views.find((r) => r.address === b.address)!
      expect(note.wake_note).toBe("split")
      expect(note).not.toHaveProperty("wake_on")
    }
  }
  s.db.query("UPDATE endpoints SET hibernate='test', wake_note='wake_failed: unavailable' WHERE id=?").run(solo.id)
  const failed = (await read(terminal.client))[0].find((r) => r.id === solo.id)!
  expect(failed.wake_failed).toBe("unavailable")
  expect(failed).not.toHaveProperty("wake_note")
  s.db.query("UPDATE endpoints SET harness_session='different',surface='mismatch' WHERE id=?").run(b.id)
  for (const views of await read(terminal.client)) expect(views.find((r) => r.address === b.address)).not.toHaveProperty("wake_note")
  s.db.query("UPDATE endpoints SET harness_session=NULL,surface=NULL WHERE id=?").run(b.id)
  s.core.adopt({ kind: "human", tty: true }, { endpoint: "coordinator", parent: "tool" })
  await s.stop()
  await s.boot()
  const again = await s.hello({ human: true, tty: true })
  for (const views of await read(again.client)) expect(views.find((r) => r.address === b.address)).not.toHaveProperty("wake_note")
  expect((await s.hello({ resume: a.token! })).id).toBe(b.id)
  for (const views of await read(again.client)) expect(views.find((r) => r.address === b.address)).not.toHaveProperty("wake_note")
})
