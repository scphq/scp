import { Database } from "bun:sqlite"
import { afterEach, expect, test } from "bun:test"
import { mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { FakeJudgeClient, RelayError } from "@scp-dev/core"
import { RelayClient } from "./client"
import { startBroker } from "./server"

const cleanups: (() => Promise<void> | void)[] = []
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn()
})

const MODEL = { id: "openai/test-judge", key_env: "JUDGE_TEST_KEY" }

test("a retry of an ask whose send is still being judged is refused until that send ends, never answered with the unsent result", async () => {
  const root = mkdtempSync(join(tmpdir(), "relay-obj-send-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const policyPath = join(root, "policy.json")
  writeFileSync(policyPath, JSON.stringify({ rules: [], judge: { mode: "enforce", model: MODEL, boundaries: [{}] } }))
  const pass = JSON.stringify({ verdict: "pass", categories: [], reason: "fine", redactions: [] })
  const broker = await startBroker({
    dir: join(root, "state"),
    policyPath,
    idleMs: 0,
    env: { JUDGE_TEST_KEY: "k-test" },
    judgeClient: () => new FakeJudgeClient([pass], { delayMs: 1500 }),
  })
  cleanups.push(() => broker.stop())
  const connect = async (hello: Parameters<RelayClient["hello"]>[0]) => {
    const client = await RelayClient.connect(broker.socket)
    cleanups.push(() => client.close())
    await client.hello(hello)
    return client
  }
  const human = await connect({ human: true, tty: true })
  await connect({ claim: { handle: "lead", harness: "codex" } })
  await human.request("obj_space_create", { slug: "scp", key: "SCP" })
  await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member" })
  const item = await human.request<{ id: string }>("obj_create", { space: "local/scp", kind: "issue", title: "decide", agent: "local/lead" })
  const first = human.request<{ message: string | null }>("obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })
  await Bun.sleep(300)
  const retried = await human.request("obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" }).then(
    () => "answered",
    (error: unknown) => (error instanceof RelayError ? error.code : "error"),
  )
  expect(retried).toBe("unavailable")
  const sent = await first
  expect(typeof sent.message).toBe("string")
  const again = await human.request<{ message: string | null }>("obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })
  expect(again.message).toBe(sent.message)
})

test("a held chat turn whose hold expires unreviewed is taken back, as a refused one is", async () => {
  const root = mkdtempSync(join(tmpdir(), "relay-obj-send-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const policyPath = join(root, "policy.json")
  writeFileSync(policyPath, JSON.stringify({ rules: [], judge: { mode: "enforce", model: MODEL, boundaries: [{}] } }))
  const hold = JSON.stringify({ verdict: "hold", categories: ["private"], reason: "test", redactions: [] })
  const clock = { now: Date.now() }
  const broker = await startBroker({
    dir: join(root, "state"),
    policyPath,
    idleMs: 0,
    now: () => clock.now,
    env: { JUDGE_TEST_KEY: "k-test" },
    judgeClient: () => new FakeJudgeClient([hold]),
  })
  cleanups.push(() => broker.stop())
  const connect = async (hello: Parameters<RelayClient["hello"]>[0]) => {
    const client = await RelayClient.connect(broker.socket)
    cleanups.push(() => client.close())
    await client.hello(hello)
    return client
  }
  const human = await connect({ human: true, tty: true })
  await connect({ claim: { handle: "lead", harness: "codex" } })
  await human.request("obj_space_create", { slug: "scp", key: "SCP" })
  await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member" })
  const item = await human.request<{ id: string; agent: string }>("obj_create", { space: "local/scp", kind: "issue", title: "decide", agent: "local/lead" })
  const db = new Database(join(root, "state", "relay.db"))
  cleanups.push(() => db.close())
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(item.agent)
  const chat = await human.request<{ id: string }>("obj_chat_start", { item: item.id })
  db.query("UPDATE obj_chats SET state = 'ready', endpoint_id = ? WHERE id = ?").run(item.agent, chat.id)
  const sent = await human.request<{ seq: number }>("obj_chat_send", { chat: chat.id, text: "internal numbers" })
  const kind = () => (db.query("SELECT from_kind FROM obj_chat_messages WHERE chat = ? AND seq = ?").get(chat.id, sent.seq) as { from_kind: string }).from_kind
  const kept = () => (db.query("SELECT value FROM obj_host_state WHERE key LIKE 'hold:%'").all() as { value: string }[]).map((r) => r.value).filter(Boolean)
  const { holds } = await human.request<{ holds: { id: string; state: string }[] }>("holds", {})
  expect(holds.map((h) => h.state)).toEqual(["held"])
  expect(kind()).toBe("pending")
  expect(kept()).toHaveLength(1)
  clock.now += 8 * 86_400_000
  const late = await human.request("hold_refuse", { id: holds[0]!.id, reason: "late" }).then(
    () => "refused",
    (error: unknown) => (error instanceof RelayError ? error.code : "error"),
  )
  expect(late).toBe("not_found")
  await Bun.sleep(50)
  expect((await human.request<{ holds: { state: string }[] }>("holds", {})).holds.map((h) => h.state)).toEqual(["expired"])
  expect(kind()).toBe("unsent")
  expect(kept()).toEqual([])
})

test("a broker restarted after a side chat went idle ends the chat at startup and starts", async () => {
  const root = mkdtempSync(join(tmpdir(), "relay-obj-send-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const clock = { now: Date.now() }
  const options = {
    dir: join(root, "state"),
    policyPath: join(root, "policy.json"),
    idleMs: 0,
    now: () => clock.now,
    objChatCommand: ["sh", "-c", "cat > /dev/null"],
  }
  const first = await startBroker(options)
  const human = await RelayClient.connect(first.socket)
  await human.hello({ human: true, tty: true })
  const lead = await RelayClient.connect(first.socket)
  await lead.hello({ claim: { handle: "lead", harness: "codex" } })
  await human.request("obj_space_create", { slug: "scp", key: "SCP" })
  await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member" })
  const item = await human.request<{ id: string; agent: string }>("obj_create", { space: "local/scp", kind: "issue", title: "decide", agent: "local/lead" })
  const db = new Database(join(root, "state", "relay.db"))
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(item.agent)
  const chat = await human.request<{ id: string }>("obj_chat_start", { item: item.id })
  db.query("UPDATE obj_chats SET state = 'ready' WHERE id = ?").run(chat.id)
  db.close()
  human.close()
  lead.close()
  await first.stop()
  clock.now += 7 * 3_600_000
  const second = await startBroker(options)
  cleanups.push(() => second.stop())
  const again = await RelayClient.connect(second.socket)
  cleanups.push(() => again.close())
  await again.hello({ human: true, tty: true })
  const { chats } = await again.request<{ chats: { id: string; state: string }[] }>("obj_chats", { item: item.id })
  expect(chats.find((c) => c.id === chat.id)?.state).toBe("ended")
})
