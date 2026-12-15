import { Database } from "bun:sqlite"
import { afterEach, expect, spyOn, test } from "bun:test"
import { ChildProcess } from "node:child_process"
import { existsSync, mkdtempSync, readFileSync, rmSync, unlinkSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { FakeJudgeClient, type ObjectivesProvider, type ObjProviderFrame, RelayError, type SendParams, type SendResult } from "@scp-dev/core"
import { startBridge } from "./bridge"
import { RelayClient } from "./client"
import { type Broker, type BrokerOptions, type LinkContext, startBroker } from "./server"
import { startFakeHubServer } from "./testing"

const cleanups: (() => Promise<void> | void)[] = []
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn()
})

const MODEL = { id: "openai/test-judge", key_env: "JUDGE_TEST_KEY" }

async function until(ready: () => boolean) {
  const deadline = Date.now() + 4000
  while (!ready()) {
    if (Date.now() > deadline) throw new Error("chat launch timed out")
    await Bun.sleep(10)
  }
}

async function chatBroker(options: Partial<BrokerOptions> = {}) {
  const dir = mkdtempSync(join(tmpdir(), "relay-digest-"))
  cleanups.push(() => rmSync(dir, { recursive: true, force: true }))
  const logs: string[] = []
  const clock = { now: Date.now() - 10_000 }
  const broker = await startBroker({
    dir,
    idleMs: 0,
    policyPath: join(dir, "policy.json"),
    now: () => clock.now,
    log: (line) => logs.push(line),
    objChatCommand: ["sh", "-c", 'cat > "$SCP_DIR/tmp" && mv "$SCP_DIR/tmp" "$SCP_DIR/input"'],
    ...options,
  })
  cleanups.push(() => broker.stop())
  const lead = await RelayClient.connect(broker.socket)
  cleanups.push(() => lead.close())
  const source = (await lead.hello({ claim: { handle: "lead", harness: "codex" } })).endpoint!.id
  await lead.request("peek_set", { level: "on" })
  const db = new Database(join(dir, "relay.db"))
  cleanups.push(() => db.close())
  db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(source)
  clock.now += 100
  const at = new Date(clock.now).toISOString()
  const event = { seq: 4, item: "obj_1", at }
  const seed = (principal: object, activity: unknown[] = [event]) =>
    JSON.stringify({
      at_seq: 4,
      context: { item: { id: event.item }, activity, agent: { principal: { kind: "agent", ...principal } } },
    })
  const input = async () => {
    const path = join(dir, "input")
    await until(() => existsSync(path))
    const line = JSON.parse(readFileSync(path, "utf8")) as {
      seed: string
      token: string
      chat: string
      peek_digest?: { at_seq: number; at: string; turns: { role: string; at: string; text: string }[] }
    }
    unlinkSync(path)
    return line
  }
  return { dir, broker, source, clock, db, logs, lead, event, seed, input }
}

async function localIssue(broker: Broker) {
  const human = await RelayClient.connect(broker.socket)
  cleanups.push(() => human.close())
  await human.hello({ human: true, tty: true })
  await human.request("obj_space_create", { slug: "scp", key: "SCP" })
  await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member" })
  const item = await human.request<{ id: string }>("obj_create", { space: "local/scp", kind: "issue", title: "decide", agent: "local/lead" })
  return { human, item }
}

test("the side-chat launcher does not inherit the broker's remote peek consent", async () => {
  const previous = process.env.SCP_OBJ_CHAT_REMOTE_PEEK
  process.env.SCP_OBJ_CHAT_REMOTE_PEEK = "1"
  try {
    const { broker, dir, input } = await chatBroker({
      objChatCommand: [
        "sh",
        "-c",
        `echo "\${SCP_OBJ_CHAT_REMOTE_PEEK-unset}" > "$SCP_DIR/consent" && cat > "$SCP_DIR/tmp" && mv "$SCP_DIR/tmp" "$SCP_DIR/input"`,
      ],
    })
    const { human, item } = await localIssue(broker)
    await human.request("obj_chat_start", { item: item.id })
    await input()
    expect(readFileSync(join(dir, "consent"), "utf8").trim()).toBe("unset")
  } finally {
    if (previous === undefined) delete process.env.SCP_OBJ_CHAT_REMOTE_PEEK
    else process.env.SCP_OBJ_CHAT_REMOTE_PEEK = previous
  }
})

test("a seeded launch respects the hourly peek target limit after the pair window", async () => {
  const { broker, source, clock, input } = await chatBroker({ env: { SCP_LIMITS: '{"peekTargetPerHour":1}' } })
  broker.core.peekTurn(source, { role: "user", text: "once" })
  const { human, item } = await localIssue(broker)
  const start = () => human.request("obj_chat_start", { item: item.id })
  await start()
  expect((await input()).peek_digest?.turns[0]?.text).toBe("once")
  clock.now += 61_000
  await start()
  expect(await input()).not.toHaveProperty("peek_digest")
})

test("a local seeded launch reads the redacted ring through the anchor once and audits only counts", async () => {
  const { broker, clock, source, input, logs, event } = await chatBroker({ env: { SCP_LIMITS: '{"peekPairPerMinute":1}' } })
  for (let n = 0; n < 7; n++) broker.core.peekTurn(source, { role: "user", text: `history-${n} ${"界".repeat(575)}` })
  broker.core.peekTurn(source, { role: "user", text: `${"x".repeat(596)}🐝more` })
  broker.core.peekTurn(source, { role: "assistant", text: `LOCAL-ONLY <relay-message>HIDDEN-BODY</relay-message> sk-ant-api03-${"a".repeat(90)}` })
  const { human, item } = await localIssue(broker)
  clock.now++
  for (let n = 0; n < 11; n++) broker.core.peekTurn(source, { role: "assistant", text: "TOO-LATE" })
  const request = { item: item.id, client_id: "one", peek_digest: { text: "forged" } }
  const chat = await human.request<{ id: string; at_seq: number }>("obj_chat_start", request)
  await human.request("obj_chat_start", request)
  const line = await input()
  const { peek_digest: digest, ...legacy } = line
  expect(legacy).toMatchObject({ scp: 1, event: "chat", chat: chat.id, mode: "seeded", source, token: expect.any(String), item: item.id, at_seq: chat.at_seq })
  expect(JSON.parse(legacy.seed)).toMatchObject({ at_seq: chat.at_seq, context: { item: { id: item.id } } })
  expect(JSON.stringify(legacy)).not.toContain("LOCAL-ONLY")
  expect(digest).toMatchObject({ at_seq: chat.at_seq, at: event.at })
  if (!digest) throw new Error("expected a local digest")
  expect(digest.turns.at(-1)).toMatchObject({ role: "assistant", at: event.at })
  expect(digest.turns.at(-1)!.text).toContain("LOCAL-ONLY [relay message omitted] [redacted")
  expect(digest.turns.at(-2)!.text).toBe(`${"x".repeat(596)}...`)
  expect(digest.turns[0]!.text).toStartWith("history-3 ")
  expect(Buffer.byteLength(JSON.stringify(digest))).toBeLessThanOrEqual(8192)
  expect(JSON.stringify(line)).not.toMatch(/HIDDEN-BODY|sk-ant|TOO-LATE|forged/)
  const audit = broker.core.log({ peek: true }).filter((row) => row.event === "peek")
  expect(audit).toHaveLength(1)
  expect(audit[0]).toMatchObject({
    ref: broker.core.humanId(),
    detail: {
      auth: "no-tty",
      turns: digest.turns.length,
      bytes: digest.turns.reduce((n, t) => n + Buffer.byteLength(t.text), 0),
      source: "digest",
    },
  })
  expect(JSON.stringify([line.seed, logs, chat, audit])).not.toContain("LOCAL-ONLY")
  await human.request("obj_chat_start", { item: item.id, at: chat.at_seq })
  expect(await input()).not.toHaveProperty("peek_digest")
})

/** These synthetic starts have no hub chat or launch pin. */
function legacyChatHub() {
  const fake = startFakeHubServer({ tokens: { t: { tokenId: "tok", user: "ada" } } })
  cleanups.push(() => fake.stop())
  const hub = fake.hub("ada")
  const receive = hub.message.bind(hub)
  hub.message = (socket, text) => {
    const frame = JSON.parse(String(text))
    if (frame.method === "hello") {
      delete frame.params.chat_sync
      delete frame.params.chat_sources
    }
    return receive(socket, JSON.stringify(frame))
  }
  return fake
}

test("a repeated active hub start launches and audits once", async () => {
  const fake = legacyChatHub()
  const { broker, dir, source, seed, event, input } = await chatBroker({
    env: { SCP_OBJ_CHAT_REMOTE_PEEK: "1" },
    objChatCommand: ["sh", "-c", 'echo run >> "$SCP_DIR/runs" && cat > "$SCP_DIR/$$" && mv "$SCP_DIR/$$" "$SCP_DIR/input"'],
    link: ({ core, hooks }) =>
      startBridge({
        url: fake.url,
        machine: "desk",
        token: "t",
        core,
        onRemote: {
          ...hooks,
          objChat(params) {
            hooks.objChat!(params)
            hooks.objChat!(params)
          },
        },
      }),
  })
  await until(() => broker.bridge!.status().connected)
  broker.core.peekTurn(source, { role: "user", text: "once" })
  const endpoint = "ada/desk/lead"
  const params = {
    endpoint,
    chat_endpoint: "chat-abcdef",
    chat: "chat_abcdef",
    token: "tok",
    item: event.item,
    at_seq: event.seq,
    seed: seed({ address: endpoint }),
  }
  fake.sockets("ada")[0]!.send(JSON.stringify({ jsonrpc: "2.0", method: "obj_chat", params }))
  expect((await input()).peek_digest?.turns[0]?.text).toBe("once")
  expect(broker.core.log({ peek: true }).filter((row) => row.event === "peek")).toHaveLength(1)
  expect(readFileSync(join(dir, "runs"), "utf8")).toBe("run\n")
})

for (const consent of [false, true]) {
  test(`a hub start keeps peek local, with operator consent ${consent}`, async () => {
    const fake = legacyChatHub()
    const hub = fake.hub("ada")
    const frames: string[] = []
    const receive = hub.message.bind(hub)
    hub.message = (socket, frame) => {
      frames.push(String(frame))
      return receive(socket, frame)
    }
    const { broker, source, logs, seed, event, input, lead } = await chatBroker({
      bridge: { url: fake.url, machine: "desk", token: "t" },
      env: consent ? { SCP_OBJ_CHAT_REMOTE_PEEK: "1" } : {},
    })
    await until(() => broker.bridge!.status().connected)
    broker.core.peekTurn(source, { role: "user", text: "LOCAL-ONLY" })
    const endpoint = "ada/desk/lead"
    const launch = {
      endpoint,
      chat_endpoint: "chat-abcdef",
      chat: "chat_abcdef",
      token: "tok",
      item: event.item,
      at_seq: 4,
      mode: "seeded",
      seed: seed({ id: "ep_hub", address: endpoint }),
      tty: true,
      peek_digest: { text: "injected" },
    }
    const send = (params: object) => fake.sockets("ada")[0]!.send(JSON.stringify({ jsonrpc: "2.0", method: "obj_chat", params }))
    send(launch)
    const line = await input()
    if (consent) expect(line.peek_digest?.turns).toEqual([{ role: "user", at: event.at, text: "LOCAL-ONLY" }])
    else expect(line).not.toHaveProperty("peek_digest")
    await until(() => frames.some((s) => s.includes("obj_chat_state")))
    expect(JSON.stringify([frames, logs, line.seed])).not.toMatch(/LOCAL-ONLY|peek_digest|injected/)
    if (!consent) return
    send({ ...launch, chat: "chat_wrong", endpoint: "ada/elsewhere/lead", seed: seed({ id: "ep_hub", address: "ada/elsewhere/lead" }) })
    expect(await input()).not.toHaveProperty("peek_digest")
    broker.core.rulesSet({ kind: "endpoint", id: source, auth: "session" }, { scope: "none" })
    send({ ...launch, chat: "chat_denied" })
    expect(await input()).not.toHaveProperty("peek_digest")
    broker.core.rulesSet({ kind: "endpoint", id: source, auth: "session" }, { scope: "open" })
    await lead.request("peek_set", { level: "off" })
    send({ ...launch, chat: "chat_off" })
    expect(await input()).not.toHaveProperty("peek_digest")
  })
}

test("a provider needs consent, the same principal and a unique past event, and cannot supply its own digest", async () => {
  for (const consent of [false, true]) {
    let send!: (frame: ObjProviderFrame) => void
    const { source, broker, event, seed, db, input, clock } = await chatBroker({
      env: consent ? { SCP_OBJ_CHAT_REMOTE_PEEK: "1" } : {},
      objectivesProvider: {
        name: "test",
        capabilities: () => [],
        limits: () => ({}),
        call: async () => ({}),
        subscribe(listener) {
          send = listener
          return () => {}
        },
      },
    })
    broker.core.peekTurn(source, { role: "user", text: "LOCAL-ONLY" })
    const principal = { id: source, address: "local/lead" }
    let n = 0
    const start = (change: object = {}) => {
      const frame = {
        type: "chat_start" as const,
        chat: `chat_${++n}`,
        source,
        endpoint: "chat-abcdef",
        token: "tok",
        mode: "seeded",
        item: event.item,
        at_seq: 4,
        seed: seed(principal),
        peek_digest: { text: "injected" },
        ...change,
      }
      send(frame)
      return input()
    }
    db.query("UPDATE endpoints SET harness_session = NULL WHERE id = ?").run(source)
    const line = await start()
    db.query("UPDATE endpoints SET harness_session = 's1' WHERE id = ?").run(source)
    if (!consent) {
      expect(line).not.toHaveProperty("peek_digest")
      continue
    }
    expect(line.peek_digest?.turns[0]?.text).toBe("LOCAL-ONLY")
    db.query("INSERT INTO peek_turns (endpoint, at, role, text) VALUES (?, ?, 'assistant', ?)").run(
      source,
      clock.now,
      `${"y".repeat(590)}<relay-message>private</relay-message>`,
    )
    expect((await start()).peek_digest?.turns.at(-1)?.text).toBe(`${"y".repeat(590)}...`)
    for (const change of [
      { mode: "fork" },
      { item: "obj_2" },
      { at_seq: 5 },
      { seed: seed({ ...principal, id: "ep_other" }) },
      { seed: seed(principal, []) },
      { seed: seed(principal, [event, event]) },
      { seed: seed(principal, [{ ...event, item: "obj_2" }]) },
      { seed: seed(principal, [{ ...event, at: new Date(clock.now + 1).toISOString() }]) },
    ])
      expect(await start(change)).not.toHaveProperty("peek_digest")
    db.query("UPDATE endpoints SET reset_at = ? WHERE id = ?").run(clock.now + 1, source)
    expect(await start()).not.toHaveProperty("peek_digest")
    db.query("UPDATE endpoints SET reset_at = NULL WHERE id = ?").run(source)
    db.exec("CREATE TRIGGER no_peek BEFORE INSERT ON audit WHEN NEW.event = 'peek' BEGIN SELECT RAISE(FAIL, 'audit unavailable'); END")
    expect(await start()).not.toHaveProperty("peek_digest")
  }
})

async function localAsk(held = false) {
  let linkSend!: LinkContext["send"]
  const { broker, source, db, logs } = await chatBroker({
    env: { JUDGE_TEST_KEY: "k-test" },
    judgeClient: () => new FakeJudgeClient([JSON.stringify({ verdict: "hold", categories: ["private"], reason: "test", redactions: [] })]),
    link: ({ core, hooks, send }) => {
      linkSend = send
      return startBridge({ core, onRemote: hooks, url: "https://hub.invalid", token: null, machine: "desk" })
    },
  })
  const { human, item } = await localIssue(broker)
  if (held) writeFileSync(broker.policyFile, JSON.stringify({ rules: [], judge: { mode: "enforce", model: MODEL, boundaries: [{}] } }))
  const ask = () =>
    human.request<{ ask: { id: string }; message: string | null; held?: boolean }>("obj_ask", { item: item.id, text: "A or B?", client_id: "ask-1" })
  const release = () => human.request<SendResult>("hold_release", { id: broker.judge.holds()[0]!.id })
  const requests = () => db.query("SELECT id FROM messages WHERE kind = 'request'").all()
  const open = () => db.query("SELECT message, comment, target FROM obj_asks").all()
  return { broker, core: broker.core, source, db, logs, item, ask, release, requests, open, linkSend }
}

for (const path of ["direct", "released", "tag-only hold", "legacy hold"]) {
  test(`an immediate reply answers the local ask exactly once (${path})`, async () => {
    const held = path !== "direct"
    const { core, source, db, item, ask, release, open } = await localAsk(held)
    const send = core.send.bind(core)
    let tag: unknown
    core.send = (from, params, origin) => {
      const sent = send(from, params, origin)
      if (params.kind === "request") {
        tag = db.query("SELECT via, json_extract(obj, '$.item') AS item FROM messages WHERE id = ?").get(sent.id)
        send(source, { to: core.addressOf(from), kind: "reply", reply_to: sent.id, body: "B" })
      }
      return sent
    }
    const result = await ask()
    if (held) {
      expect(result.held).toBe(true)
      db.exec("UPDATE obj_items SET agent = NULL, last_agent = NULL")
      if (path === "legacy hold") db.exec("UPDATE judge_holds SET origin = json_remove(origin, '$.obj')")
      else if (path === "tag-only hold") db.exec("UPDATE judge_holds SET origin = json_remove(origin, '$.obj.comment', '$.obj.to')")
      else db.exec("DELETE FROM obj_host_state WHERE key LIKE 'hold:%'")
      await release()
    }
    expect(db.query("SELECT body, reply_to FROM obj_comments WHERE kind = 'answer'").all()).toEqual([{ body: "B", reply_to: result.ask.id }])
    expect(db.query("SELECT id FROM obj_events WHERE type = 'answered'").all()).toHaveLength(1)
    expect(open()).toEqual([])
    expect(tag).toEqual({ via: "local/#obj.scp.1", item: item.id })
  })
}

for (const held of [false, true]) {
  test(`a failed local ask insert rolls back the ${held ? "release" : "send"} and allows a retry`, async () => {
    const { broker, core, source, db, ask, release, requests, open } = await localAsk(held)
    if (held) expect((await ask()).held).toBe(true)
    const wakesRoot = core.wakesRoot.bind(core)
    let wakes = 0
    core.wakesRoot = (endpoint) => {
      if (endpoint === source) wakes++
      return wakesRoot(endpoint)
    }
    const deliveries = () => db.query("SELECT message_id FROM deliveries WHERE endpoint = ?").all(source)
    const before = deliveries()
    db.exec("CREATE TRIGGER no_ask BEFORE INSERT ON obj_asks BEGIN SELECT RAISE(FAIL, 'ask unavailable'); END")
    const failure = held ? await release().catch((error: unknown) => error) : await ask()
    expect(requests()).toEqual([])
    expect(deliveries()).toEqual(before)
    expect(wakes).toBe(0)
    expect(open()).toEqual([])
    expect(failure).toMatchObject(held ? { code: "unavailable" } : { message: null, pending: false, error: "unavailable" })
    if (held) expect(broker.judge.holds()[0]!.state).toBe("held")
    db.exec("DROP TRIGGER no_ask")
    const message = held ? (await release()).id : (await ask()).message
    expect(message).toBeString()
    expect(requests()).toEqual([{ id: message }])
    expect(open()).toEqual([{ message, target: source, comment: expect.any(String) }])
    expect(deliveries()).toContainEqual({ message_id: message })
    expect(wakes).toBe(1)
  })
}

test("a local ask hold and its compatibility record commit together", async () => {
  const { broker, core, source, db, ask, item } = await localAsk(true)
  db.exec("CREATE TRIGGER no_side BEFORE INSERT ON obj_host_state WHEN NEW.key LIKE 'hold:%' BEGIN SELECT RAISE(FAIL, 'hold unavailable'); END")
  expect(await ask()).toMatchObject({ message: null, error: "unavailable" })
  expect(broker.judge.holds()).toEqual([])
  db.exec("DROP TRIGGER no_side")
  const result = await ask()
  expect(result.held).toBe(true)
  const id = broker.judge.holds()[0]!.id
  const saved = JSON.parse(core.objState(`hold:${id}`)!)
  expect(saved).toEqual({
    comment: result.ask.id,
    to: source,
    via: "local/#obj.scp.1",
    obj: { space: "local/scp", item: item.id, seq: expect.any(Number), type: "asked" },
  })
  const row = db.query("SELECT origin FROM judge_holds WHERE id = ?").get(id) as { origin: string }
  expect(JSON.parse(row.origin).obj).toEqual(saved)
})

for (const step of ["bridge notification", "wake", "judge bookkeeping", "outbox flush"]) {
  test(`a local ask keeps the committed id and replays it after a failed ${step}`, async () => {
    const { broker, core, ask, requests, open, logs } = await localAsk()
    const fail = (): never => {
      throw new Error("unavailable")
    }
    if (step === "bridge notification") broker.bridge!.local = fail
    if (step === "wake") core.wakesRoot = fail
    if (step === "judge bookkeeping") {
      const judge = broker.judge.send.bind(broker.judge)
      broker.judge.send = async (...args) => {
        await judge(...args)
        return fail()
      }
    }
    if (step === "outbox flush") {
      const take = core.takeObjOutbox.bind(core)
      core.takeObjOutbox = () => {
        core.takeObjOutbox = take
        return fail()
      }
    }
    const sent = await ask()
    expect(sent.message).toBeString()
    expect(await ask()).toEqual(sent)
    expect(requests()).toEqual([{ id: sent.message }])
    expect(open()).toMatchObject([{ message: sent.message, comment: sent.ask.id }])
    expect(logs).toContainEqual(expect.stringContaining("Objectives ask"))
  })
}

test("a failed judge receipt leaves a local ask released with the original held result", async () => {
  const { broker, db, ask, release, requests, open } = await localAsk(true)
  const held = await ask()
  db.exec("CREATE TRIGGER no_receipt BEFORE INSERT ON judge_sent BEGIN SELECT RAISE(FAIL, 'receipt unavailable'); END")
  const sent = await release()
  expect(broker.judge.holds()[0]!.state).toBe("released")
  expect(await ask()).toEqual(held)
  expect(requests()).toEqual([{ id: sent.id }])
  expect(open()).toMatchObject([{ message: sent.id, comment: held.ask.id }])
})

test("a duplicate legacy release registers the saved ask even if the override audit fails", async () => {
  const { core, source, db, ask, release, requests, open } = await localAsk(true)
  const held = await ask()
  db.exec("UPDATE judge_holds SET origin = json_remove(origin, '$.obj')")
  const row = db.query("SELECT id, from_ep, params FROM judge_holds").get() as { id: string; from_ep: string; params: string }
  const sent = core.send(row.from_ep, JSON.parse(row.params) as SendParams, { objectives: true })
  expect(open()).toEqual([])
  db.exec("CREATE TRIGGER no_audit BEFORE INSERT ON audit WHEN NEW.event = 'judge_override' BEGIN SELECT RAISE(FAIL, 'audit unavailable'); END")
  expect(await release()).toMatchObject({ id: sent.id, duplicate: true })
  expect(requests()).toEqual([{ id: sent.id }])
  expect(db.query("SELECT via, json_extract(obj, '$.type') AS type FROM messages WHERE id = ?").get(sent.id)).toEqual({
    via: "local/#obj.scp.1",
    type: "asked",
  })
  expect(open()).toEqual([{ message: sent.id, comment: held.ask.id, target: source }])
  expect(core.objState(`hold:${row.id}`)).toBe("")
})

test("a forwarded local ask keeps the trusted tag through judging and registers it only after forwarding", async () => {
  const { broker, core, source, item, ask, open, requests, db } = await localAsk()
  core.isRemote = () => true
  const judge = broker.judge.send.bind(broker.judge)
  let trusted: unknown
  broker.judge.send = (from, params, origin, deliver) => {
    trusted = origin.obj
    return judge(from, params, origin, deliver)
  }
  const calls: unknown[] = []
  broker.bridge!.forward = async (from, params, origin) => {
    calls.push({ params, origin, open: open() })
    const sent = { id: "msg_remote", thread: params.thread!, hop: 0, deliveries: [] }
    core.recordForward(from, params, sent, origin)
    return sent
  }
  const result = await ask()
  expect(result.message).toBe("msg_remote")
  expect(calls).toHaveLength(1)
  expect(calls[0]).toMatchObject({ params: { kind: "request" }, open: [] })
  expect(calls[0]).not.toHaveProperty("params.obj")
  expect(calls[0]).not.toHaveProperty("origin.obj")
  expect(calls[0]).not.toHaveProperty("origin.objectives")
  expect(requests()).toEqual([{ id: result.message }])
  const row = db.query("SELECT via, obj FROM messages WHERE id = ?").get(result.message) as { via: string; obj: string }
  expect(row.via).toBe("local/#obj.scp.1")
  expect(JSON.parse(row.obj)).toMatchObject({ item: item.id, type: "asked" })
  expect(open()).toEqual([{ message: result.message, comment: result.ask.id, target: source }])
  expect(trusted).toMatchObject({ comment: result.ask.id, to: source, via: "local/#obj.scp.1", obj: { item: item.id } })
})

test("a forwarded ask keeps its hold when the side record fails", async () => {
  const { broker, core, db, ask, logs } = await localAsk()
  core.isRemote = () => true
  let forwards = 0
  broker.bridge!.forward = async (_, params) => {
    const id = `hold_remote_${++forwards}`
    return { id, thread: params.thread!, hop: 0, deliveries: [], held: { hold_id: id, side: "egress" } }
  }
  const objState = core.objState.bind(core)
  spyOn(core, "objState").mockImplementation((key, value) => {
    if (key === "hold:hold_remote_1" && value !== undefined) throw new Error("storage failure")
    return objState(key, value)
  })
  const sent = await ask()
  expect(sent).toMatchObject({ held: true, message: null, pending: false })
  expect(await ask()).toEqual(sent)
  expect(forwards).toBe(1)
  expect(core.objState("hold:hold_remote_1")).toBeNull()
  expect(db.query("SELECT error FROM obj_comments WHERE id = ?").get(sent.ask.id)).toEqual({ error: "held" })
  expect(logs).toContainEqual(expect.stringContaining("hold_remote_1"))
})

test("a local ask keeps its hold when reporting the hold fails", async () => {
  const { broker, core, db, ask, logs } = await localAsk(true)
  spyOn(core.objectives, "askSent").mockImplementationOnce(() => {
    throw new Error("storage failure")
  })
  const sent = await ask()
  expect(sent).toMatchObject({ held: true, message: null, pending: false })
  expect(await ask()).toEqual(sent)
  expect(broker.judge.holds()).toHaveLength(1)
  const id = broker.judge.holds()[0]!.id
  expect(JSON.parse(core.objState(`hold:${id}`)!)).toMatchObject({ comment: sent.ask.id })
  expect(db.query("SELECT error FROM obj_comments WHERE id = ?").get(sent.ask.id)).toEqual({ error: null })
  expect(logs).toContainEqual(expect.stringContaining(`Objectives hold marker failed for comment ${sent.ask.id} hold:${id}`))
})

test("a forwarded ask keeps its message id when local registration fails", async () => {
  const { broker, core, db, ask, logs } = await localAsk()
  core.isRemote = () => true
  let forwards = 0
  broker.bridge!.forward = async (from, params, origin) => {
    const sent = { id: `msg_remote_${++forwards}`, thread: params.thread!, hop: 0, deliveries: [] }
    core.recordForward(from, params, sent, origin)
    return sent
  }
  db.exec("CREATE TRIGGER no_ask BEFORE INSERT ON obj_asks BEGIN SELECT RAISE(FAIL, 'ask unavailable'); END")
  const sent = await ask()
  expect(sent.message).toBe("msg_remote_1")
  expect(logs).toContainEqual(expect.stringContaining("Objectives ask bookkeeping failed"))
  db.exec("DROP TRIGGER no_ask")
  expect(await ask()).toEqual(sent)
  expect(forwards).toBe(1)
})

test("a link send cannot supply Objectives metadata to the judge or tag a message", async () => {
  const { broker, core, db, linkSend } = await localAsk()
  const judge = broker.judge.send.bind(broker.judge)
  let seen: unknown
  broker.judge.send = (from, params, origin, deliver) => {
    seen = origin
    return judge(from, params, origin, deliver)
  }
  const origin = { tty: true, objectives: true, obj: { via: "local/#obj.scp.1", obj: {}, comment: "fake" } }
  const sent = await linkSend(core.humanId(), { to: "local/lead", body: "hello" }, origin)
  expect(seen).toEqual({ tty: true })
  expect(db.query("SELECT via, obj FROM messages WHERE id = ?").get(sent.id)).toEqual({ via: null, obj: null })
})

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

async function chatSetup(held: boolean) {
  const root = mkdtempSync(join(tmpdir(), "relay-obj-send-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const policyPath = join(root, "policy.json")
  if (held) writeFileSync(policyPath, JSON.stringify({ rules: [], judge: { mode: "enforce", model: MODEL, boundaries: [{}] } }))
  const hold = JSON.stringify({ verdict: "hold", categories: ["private"], reason: "test", redactions: [] })
  const clock = { now: Date.now() }
  const logs: string[] = []
  const broker = await startBroker({
    dir: join(root, "state"),
    policyPath,
    idleMs: 0,
    now: () => clock.now,
    log: (line) => logs.push(line),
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
  const send = () => human.request<{ id: string; seq: number }>("obj_chat_send", { chat: chat.id, text: "a turn", client_id: "turn" })
  const turns = () => db.query("SELECT seq, from_kind, text FROM obj_chat_messages WHERE chat = ? ORDER BY seq").all(chat.id)
  const deliveries = () =>
    db
      .query<{ id: string }, [string, string]>(
        "SELECT m.id FROM messages m JOIN deliveries d ON d.message_id = m.id WHERE m.thread = ? AND d.endpoint = ? ORDER BY d.seq",
      )
      .all(`chat:${chat.id}`, item.agent)
  return { broker, human, connect, db, clock, chat, item, logs, send, turns, deliveries }
}

for (const state of ["unsent", "pending"]) {
  const failure = state === "pending" ? "the link write and take-back fail" : "the link write fails"
  for (const decision of ["refused", "expired"] as const) {
    test(`after ${failure}, the broker blocks release and the chat turn stays ${state} when the hold is ${decision}`, async () => {
      const { broker, human, db, clock, send, turns, deliveries } = await chatSetup(true)
      broker.core.objState("hold:") // The host state table is created on first use.
      db.exec("CREATE TRIGGER no_link BEFORE INSERT ON obj_host_state WHEN NEW.key LIKE 'hold:%' BEGIN SELECT RAISE(FAIL, 'link failed'); END")
      if (state === "pending") {
        db.exec("CREATE TRIGGER no_unsend BEFORE UPDATE ON obj_chat_messages WHEN NEW.from_kind = 'unsent' BEGIN SELECT RAISE(FAIL, 'unsend failed'); END")
      }
      await expect(send()).rejects.toMatchObject({ message: "internal error" })
      expect(db.query("SELECT client_id FROM obj_idem WHERE client_id = 'turn'").all()).toEqual(state === "pending" ? [{ client_id: "turn" }] : [])
      db.exec("DROP TRIGGER no_link; DROP TRIGGER IF EXISTS no_unsend")
      const id = broker.judge.holds()[0]!.id
      expect(broker.judge.show(id).state).toBe("held")
      expect(broker.core.objState(`hold:${id}`)).toBeNull()
      const expected = [{ seq: 1, from_kind: state, text: state === "pending" ? "a turn" : "" }]
      expect(turns()).toEqual(expected)
      expect(deliveries()).toEqual([])
      await expect(human.request("hold_release", { id })).rejects.toMatchObject({
        code: "unavailable",
        message: expect.stringContaining("Objectives record is missing"),
      })
      expect(broker.judge.show(id).state).toBe("held")
      expect(deliveries()).toEqual([])
      expect(turns()).toEqual(expected)
      if (decision === "refused") await human.request("hold_refuse", { id, reason: "declined" })
      else {
        clock.now += 8 * 86_400_000
        broker.judge.sweep()
      }
      expect(broker.judge.show(id).state).toBe(decision)
      expect(deliveries()).toEqual([])
      expect(turns()).toEqual(expected)
    })
  }
}

test("a failed chatSent marks a delivered turn unsent and a retry with the same client_id delivers again", async () => {
  const { db, send, turns, deliveries } = await chatSetup(false)
  db.exec("CREATE TRIGGER no_sent BEFORE UPDATE ON obj_chat_messages WHEN NEW.from_kind = 'human' BEGIN SELECT RAISE(FAIL, 'sent failed'); END")
  await expect(send()).rejects.toMatchObject({ message: "internal error" })
  const first = deliveries()
  expect(first).toHaveLength(1)
  const unsent = { seq: 1, from_kind: "unsent", text: "" }
  expect(turns()).toEqual([unsent])
  expect(db.query("SELECT client_id FROM obj_idem WHERE client_id = 'turn'").all()).toEqual([])
  db.exec("DROP TRIGGER no_sent")
  const retry = await send()
  expect(retry.seq).toBe(2)
  expect(retry.id).not.toBe(first[0]!.id)
  expect(deliveries()).toEqual([...first, { id: retry.id }])
  expect(turns()).toEqual([unsent, { seq: 2, from_kind: "human", text: "a turn" }])
})

for (const held of [false, true]) {
  test(`a ${held ? "released" : "direct"} ask writes its topic and event with the request`, async () => {
    const { human, db, item } = await chatSetup(held)
    const send = () => human.request<{ message: string | null }>("obj_ask", { item: item.id, text: "A or B?" })
    db.exec(`
      CREATE TRIGGER require_tag BEFORE INSERT ON messages WHEN NEW.kind = 'request' AND (NEW.obj IS NULL OR NEW.via IS NULL)
      BEGIN SELECT RAISE(ABORT, 'missing tag'); END;
      CREATE TRIGGER no_retag BEFORE UPDATE OF obj, via ON messages WHEN OLD.kind = 'request'
      BEGIN SELECT RAISE(ABORT, 'second tag'); END;
    `)
    const ask = await send()
    let id = ask.message
    if (held) {
      const { holds } = await human.request<{ holds: { id: string }[] }>("holds")
      const hold = holds[0]!.id
      db.query("UPDATE judge_holds SET origin = json_remove(origin, '$.obj') WHERE id = ?").run(hold)
      id = (await human.request<{ id: string }>("hold_release", { id: hold })).id
    }
    expect(id).toBeString()
    const row = db.query("SELECT via, obj FROM messages WHERE id = ?").get(id) as { via: string; obj: string }
    expect(row.via).toBe("local/#obj.scp.1")
    expect(JSON.parse(row.obj)).toMatchObject({ type: "asked", item: item.id })
  })

  test(`a ${held ? "released" : "direct"} chat turn cannot commit without its tag`, async () => {
    const { human, db, chat, item } = await chatSetup(held)
    const send = () => human.request("obj_chat_send", { chat: chat.id, text: "a turn" })
    let deliver = send
    if (held) {
      await send()
      const { holds } = await human.request<{ holds: { id: string }[] }>("holds")
      const id = holds[0]!.id
      deliver = () => human.request("hold_release", { id })
    }
    db.exec(`
      CREATE TRIGGER fail_insert BEFORE INSERT ON messages WHEN NEW.obj IS NOT NULL AND NEW.thread LIKE 'chat:%'
      BEGIN SELECT RAISE(ABORT, 'tag failed'); END;
      CREATE TRIGGER fail_update BEFORE UPDATE OF obj ON messages WHEN NEW.thread LIKE 'chat:%'
      BEGIN SELECT RAISE(ABORT, 'tag failed'); END;
    `)
    const turns = () => db.query("SELECT obj FROM messages WHERE thread = ?").all(`chat:${chat.id}`) as { obj: string }[]
    expect(await deliver().catch((error: unknown) => error)).toBeInstanceOf(RelayError)
    expect(turns()).toEqual([])
    db.exec("DROP TRIGGER fail_insert; DROP TRIGGER fail_update")
    await deliver()
    expect(turns().map((row) => JSON.parse(row.obj))).toEqual([expect.objectContaining({ type: "chat", chat: chat.id, item: item.id })])
  })
}

for (const legacy of [false, true]) {
  test(`a held ${legacy ? "legacy" : "tagged"} ask with a missing record can only be refused and still expires`, async () => {
    const { human, item, db, broker, clock } = await chatSetup(true)
    await human.request("obj_ask", { item: item.id, text: "A or B?" })
    const id = broker.judge.holds()[0]!.id
    if (legacy) db.query("UPDATE judge_holds SET origin = json_remove(origin, '$.obj') WHERE id = ?").run(id)
    else db.query("UPDATE judge_holds SET origin = json_remove(origin, '$.obj.comment', '$.obj.to') WHERE id = ?").run(id)
    db.query("DELETE FROM obj_host_state WHERE key = ?").run(`hold:${id}`)
    await expect(human.request("hold_release", { id })).rejects.toThrow("this hold can only be refused because its Objectives record is missing")
    expect(db.query("SELECT id FROM messages WHERE kind = 'request'").all()).toEqual([])
    expect(broker.judge.show(id).state).toBe("held")
    clock.now += 8 * 86_400_000
    broker.judge.sweep()
    expect(broker.judge.show(id)).toMatchObject({ state: "expired" })
    expect(broker.judge.show(id).body).toBeUndefined()
  })
}

test("a failed watcher lookup retries the middle event and the rest once for each watcher", async () => {
  const { broker, human, connect, db } = await chatSetup(false)
  const other = await connect({ human: true, tty: true })
  const watch = async (client: RelayClient) => {
    const seqs: number[] = []
    client.onNotification((method, params) => {
      if (method === "obj") seqs.push((params as { seq: number }).seq)
    })
    await client.request("obj_watch", {})
    return seqs
  }
  const a = await watch(human)
  const b = await watch(other)
  const { objectives } = broker.core
  const eventFor = objectives.eventFor.bind(objectives)
  const { seq } = db.query("SELECT seq FROM obj_spaces WHERE slug = 'scp'").get() as { seq: number }
  let middle = 0
  objectives.eventFor = (caller, event) => {
    if (event.seq === seq + 2 && ++middle === 2) throw new RelayError("unavailable", "lookup failed")
    return eventFor(caller, event)
  }
  const ops = ["one", "two", "three"].map((title) => ({ method: "obj_create", params: { space: "scp", kind: "issue", title } }))
  await human.request("obj_batch", { ops })
  await human.request("whoami")
  await other.request("whoami")
  expect(a).toEqual([seq + 1, seq + 2, seq + 3])
  expect(b).toEqual(a)
})

test("a failed fleet visibility lookup leaves whoami alone and retries for both watchers without another request", async () => {
  const { broker, human, connect, item } = await chatSetup(false)
  const scoped = await connect({ human: true, tty: false })
  const watch = async (client: RelayClient) => {
    const ids: string[] = []
    client.onNotification((method, params) => {
      const event = params as { type: string; id: string }
      if (method === "fleet" && event.type === "message") ids.push(event.id)
    })
    await client.request("watch")
    return ids
  }
  const a = await watch(human)
  const b = await watch(scoped)
  const { core } = broker
  const visible = core.visibleTo.bind(core)
  core.visibleTo = () => {
    core.visibleTo = visible
    throw new RelayError("unavailable", "lookup failed")
  }
  const obj = { space: "local/scp", item: item.id, seq: 1, type: "assigned" }
  core.objProviderMessage({ from: null, to: item.agent, kind: "status", text: "assigned", thread: `obj:${item.id}`, via: "local/#obj.scp.1", obj })
  const delivered = [human, scoped].map(
    (client) =>
      new Promise<void>((resolve) =>
        client.onNotification((method, params) => {
          if (method === "fleet" && (params as { type: string }).type === "message") resolve()
        }),
      ),
  )
  expect(await human.request("whoami")).toMatchObject({ address: "local/" })
  expect(a).toEqual([])
  await Promise.all(delivered)
  expect(a).toHaveLength(1)
  expect(b).toEqual(a)
})

test("a broken event leaves later requests and committed sends alone", async () => {
  const { human, connect, broker, db, logs } = await chatSetup(false)
  const other = await connect({ claim: { handle: "other", harness: "codex" } })
  await human.request("obj_watch", {})
  broker.core.objectives.eventFor = () => {
    throw new Error("broken event")
  }
  broker.core.objCall({ kind: "human", tty: true }, "obj_create", { space: "scp", kind: "issue", title: "work" })
  expect(await other.request("whoami")).toMatchObject({ address: "local/other" })
  const sent = await other.request<{ id: string }>("send", { to: "local/lead", body: "hello" })
  expect(db.query("SELECT body FROM messages WHERE id = ?").get(sent.id)).toEqual({ body: "hello" })
  expect(broker.core.takeObjOutbox().events).toHaveLength(1)
  expect(logs.some((line) => line.includes("broken event"))).toBe(true)
})

test("a chat stop kills the launcher before the first failed endpoint lookup and retries the lookup", async () => {
  const { broker } = await chatBroker({ objChatCommand: ["sleep", "5"] })
  const { human, item } = await localIssue(broker)
  const chat = await human.request<{ id: string }>("obj_chat_start", { item: item.id })
  const kill = spyOn(ChildProcess.prototype, "kill")
  cleanups.push(() => kill.mockRestore())
  const killedAtLookup: boolean[] = []
  broker.core.objChatEndpoint = () => {
    killedAtLookup.push(kill.mock.calls.length > 0)
    throw new Error("lookup failed")
  }
  await human.request("obj_chat_end", { chat: chat.id })
  expect(killedAtLookup[0]).toBe(true)
  await human.request("whoami")
  expect(killedAtLookup.length).toBeGreaterThan(1)
})

test("polling during a brief lookup failure keeps the chat stop for recovery", async () => {
  const { human, broker, chat, clock } = await chatSetup(false)
  const endpoint = broker.core.objChatEndpoint.bind(broker.core)
  let broken = true
  const recovered: string[] = []
  broker.core.objChatEndpoint = (handle) => {
    if (broken) throw new Error("lookup failed")
    recovered.push(handle)
    return endpoint(handle)
  }
  await human.request("obj_chat_end", { chat: chat.id })
  for (let i = 0; i < 20; i++) {
    clock.now += 25
    await human.request("whoami")
  }
  broken = false
  await human.request("whoami")
  await human.request("whoami")
  expect(recovered).toHaveLength(1)
})

test("the broker sweeper counts one failure per second before letting the next event through", async () => {
  const intervals = spyOn(globalThis, "setInterval")
  cleanups.push(() => intervals.mockRestore())
  const { human, broker, logs, clock } = await chatSetup(false)
  const sweep = intervals.mock.calls.find(([, ms]) => ms === 600_000)?.[0]
  intervals.mockRestore()
  if (typeof sweep !== "function") throw new Error("missing sweep")
  await human.request("obj_watch", {})
  const { core } = broker
  const seqs: number[] = []
  human.onNotification((method, params) => {
    if (method === "obj") seqs.push((params as { seq: number }).seq)
  })
  for (const title of ["one", "two"]) core.objCall({ kind: "human", tty: true }, "obj_create", { space: "scp", kind: "issue", title })
  const eventFor = core.objectives.eventFor.bind(core.objectives)
  let first: number | undefined
  core.objectives.eventFor = (caller, event) => {
    first ??= event.seq
    if (event.seq === first) throw new Error("broken event")
    return eventFor(caller, event)
  }
  sweep()
  clock.now += 999
  for (let i = 0; i < 20; i++) sweep()
  expect(logs.at(-1)).toContain("kept after attempt 1:")
  clock.now++
  for (let attempt = 2; attempt < 20; attempt++) {
    sweep()
    clock.now += 1000
  }
  expect(logs.at(-1)).toContain("kept after attempt 19:")
  sweep()
  expect(logs.at(-1)).toContain("dropped after attempt 20:")
  await human.request("whoami")
  expect(seqs).toEqual([first! + 1])
})

for (const method of ["obj", "obj_chat"]) {
  test(`an unauthorized watcher does not block another watcher's ${method} frames`, async () => {
    const { human, connect, db, chat, broker } = await chatSetup(false)
    const gone = await connect({ claim: { handle: "gone", harness: "codex" } })
    await gone.request("obj_watch", {})
    await human.request("obj_watch", {})
    const frames: unknown[] = []
    human.onNotification((name, params) => {
      if (name === method) frames.push(params)
    })
    db.exec("DELETE FROM endpoints WHERE handle = 'gone'")
    if (method === "obj_chat") await human.request("obj_chat_send", { chat: chat.id, text: "a turn" })
    else await human.request("obj_create", { space: "scp", kind: "issue", title: "work" })
    expect(frames).toHaveLength(1)
    expect(broker.core.takeObjOutbox()).toEqual({ events: [], chats: [], deliveries: [] })
  })
}

test("a held chat turn whose hold expires unreviewed is taken back, as a refused one is", async () => {
  const { human, db, clock, chat } = await chatSetup(true)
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

const home = `h_${"1".repeat(32)}`
const a = `s_${"1".repeat(32)}`
const b = `s_${"2".repeat(32)}`

async function providerTurns(call: ObjectivesProvider["call"]) {
  const root = mkdtempSync(join(tmpdir(), "broker-provider-"))
  cleanups.push(() => rmSync(root, { recursive: true, force: true }))
  const clock = { now: Date.now() }
  const start = async (binding: string | null = home, startup?: () => Promise<void>) => {
    const broker = await startBroker({
      dir: root,
      policyPath: join(root, "policy.json"),
      idleMs: 0,
      now: () => clock.now,
      objectivesRetryMs: 100,
      objectivesProvider: {
        name: "test",
        ...(startup && { start: startup }),
        capabilities: () => ["objectives.chat"],
        limits: () => ({}),
        providerOps: () => (binding ? { version: 1, home: binding } : undefined),
        call,
      },
    })
    cleanups.push(() => broker.stop())
    const human = await RelayClient.connect(broker.socket)
    cleanups.push(() => human.close())
    await human.hello({ human: true, tty: true })
    const send = () => human.request<{ id: string; seq: number }>("obj_chat_send", { chat: "chat_test", text: "turn", client_id: "key" })
    return { broker, send }
  }
  const first = await start()
  const lead = await RelayClient.connect(first.broker.socket)
  cleanups.push(() => lead.close())
  await lead.hello({ claim: { handle: "lead", harness: "codex" } })
  return { ...first, clock, start, root }
}

function plan(op_id: string, address: string | null = "local/lead") {
  return {
    op_id,
    state: "planned",
    expires_at: new Date(Date.now() + 86_400_000).toISOString(),
    result: { seq: 1, send: { to: "ep_lead", address, text: "turn", thread: "chat:chat_test" } },
  }
}

test("a refused replay cannot see the host copy and a stale acknowledgement keeps the replacement job", async () => {
  const pause = Promise.withResolvers<void>()
  const started = Promise.withResolvers<void>()
  const next = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  cleanups.push(() => {
    pause.resolve()
    release.resolve()
  })
  let request = 0
  const finishes: unknown[] = []
  const s = await providerTurns(async (_, method, p) => {
    if (method === "provider_send") {
      request++
      if (request === 2) throw new RelayError("not_found", "read revoked")
      return plan(request === 1 ? a : b)
    }
    if (method === "provider_idem_store") {
      finishes.push(p.expected_op)
      if (p.expected_op === a) {
        started.resolve()
        await pause.promise
        return { status: "stale" }
      }
      next.resolve()
      await release.promise
      return { status: "stored" }
    }
    if (method === "obj_chat_sent") return { ok: true }
    throw new RelayError("method_not_found", method)
  })
  const first = await s.send()
  await started.promise
  await expect(s.send()).rejects.toMatchObject({ code: "not_found" })
  const core = s.broker.core
  expect(core.objProviderSend(core.humanId(), "key")?.result).toEqual(first)
  s.clock.now += 86_400_000
  const second = await s.send()
  expect(second.id).not.toBe(first.id)
  expect(core.objJobsDue()).toHaveLength(2)
  pause.resolve()
  await next.promise
  expect(core.objJobsDue()).toMatchObject([{ payload: { expected_op: b, result: second } }])
  expect(core.objProviderSend(core.humanId(), "key")?.result).toEqual(second)
  expect(finishes).toEqual([a, b])
  release.resolve()
})

test("a failed synchronous forget survives a two-day clock jump and restart on an unreachable original binding", async () => {
  const paused = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  cleanups.push(() => release.resolve())
  const calls: string[] = []
  let forgotten = false
  const s = await providerTurns(async (_, method, p) => {
    calls.push(method)
    if (method === "provider_send") return forgotten ? plan(b) : plan(a, null)
    if (method === "obj_chat_unsend" || method === "obj_chat_sent") return { ok: true }
    if (method === "provider_idem_store") {
      if (p.expected_op === b) return { status: "stored" }
      expect(p.expected_op).toBe(a)
      expect(p.result).toBeNull()
      const tries = calls.filter((c) => c === method).length
      if (tries === 1) {
        paused.resolve()
        await release.promise
      }
      if (tries < 4) throw new RelayError("unavailable", "offline")
      forgotten = true
      return { status: "forgotten" }
    }
    throw new RelayError("method_not_found", method)
  })
  await expect(s.send()).rejects.toMatchObject({ code: "not_found" })
  await paused.promise
  await expect(s.send()).rejects.toMatchObject({ code: "unavailable" })
  const core = s.broker.core
  const caller = core.humanId()
  const id = core.objProviderSend(caller, "key")!.job!
  s.clock.now += 2 * 86_400_000
  await expect(s.send()).rejects.toMatchObject({ code: "unavailable" })
  expect(core.objJobLive(id)).toBe(true)
  expect(core.objProviderSend(caller, "key")).toMatchObject({ state: "forget", job: id, op_id: a })
  expect(expiryRows(s.broker)).toEqual([])
  await s.broker.stop()
  release.resolve()
  expect(calls).toEqual(["provider_send", "obj_chat_unsend", "provider_idem_store", "provider_idem_store", "provider_idem_store"])
  const reboot = await s.start()
  expect(await reboot.send()).toMatchObject({ id: expect.any(String) })
  expect(forgotten).toBe(true)
  expect(calls.slice(5, 7)).toEqual(["provider_idem_store", "provider_send"])
})

const otherHome = `h_${"2".repeat(32)}`

function expiryRows(broker: Broker) {
  return broker.core.log().filter((row) => row.event === "provider_forget_expired")
}

async function pendingForget(oldTarget?: string) {
  const calls: unknown[] = []
  const s = await providerTurns(async (_, method, p) => {
    if (method === "provider_send" || method === "obj_chat_send") {
      calls.push({ rpc: method, ...p })
      return method === "provider_send" ? plan(b) : plan(b).result
    }
    if (method === "provider_idem_store") {
      if (p.result !== null) return { status: "stored" }
      calls.push({ rpc: method, ...p })
      return { status: "forgotten" }
    }
    if (method === "obj_chat_sent" || method === "obj_idem_store") return { ok: true }
    throw new RelayError("method_not_found", method)
  })
  const core = s.broker.core
  const caller = core.humanId()
  const target = oldTarget ?? core.objExternal!.binding!()!.target
  const expires = s.clock.now + 42_000
  core.objQueueFinish(caller, "key", { target, home, op_id: a, state: "planned", expires }, null)
  const id = core.objProviderSend(caller, "key")!.job!
  await s.broker.stop()
  s.clock.now = expires - 1
  return { ...s, caller, expires, id, calls }
}

for (const binding of [otherHome, null])
  test(`key reuse expires a pending forget at the deadline after ${binding ? "a home change" : "downgrade to legacy"}`, async () => {
    const s = await pendingForget()
    const { broker, send } = await s.start(binding)
    const core = broker.core
    core.objJobsDue = () => []
    await expect(send()).rejects.toMatchObject({ code: "unavailable" })
    expect(core.objJobLive(s.id)).toBe(true)
    expect(core.objProviderSend(s.caller, "key")).toMatchObject({ state: "forget", job: s.id, expires: s.expires })
    expect(expiryRows(broker)).toEqual([])
    expect(s.calls).toEqual([])

    s.clock.now++
    expect(await send()).toMatchObject({ id: expect.any(String) })
    expect(core.objJobLive(s.id)).toBe(false)
    const copy = core.objProviderSend(s.caller, "key")
    if (binding) expect(copy).toMatchObject({ home: binding, op_id: b, state: "stored" })
    else expect(copy).toBeNull()
    const rows = expiryRows(broker)
    expect(rows).toHaveLength(1)
    expect(rows[0]).toMatchObject({ endpoint: null, ref: null, at: new Date(s.expires).toISOString() })
    expect(rows[0]!.detail).toEqual({ home, op_id: a, key: "key", reason: binding ? "binding_changed" : "downgraded" })
    const params = { chat: "chat_test", text: "turn", client_id: "key" }
    expect(s.calls).toEqual([binding ? { rpc: "provider_send", method: "obj_chat_send", home: binding, params } : { rpc: "obj_chat_send", ...params }])
  })

for (const [change, binding, oldTarget] of [
  ["new target", home, "old"],
  ["new home", otherHome],
  ["downgrade", null],
] as const)
  test(`the job loop expires a pending forget at the deadline even during backoff (${change})`, async () => {
    const s = await pendingForget(oldTarget)
    const before = await s.start(binding)
    expect(before.broker.core.objJobLive(s.id)).toBe(true)
    expect(before.broker.core.objJobsDue()).toEqual([])
    await before.broker.stop()
    s.clock.now++
    const { broker, send } = await s.start(binding)
    expect(broker.core.objJobLive(s.id)).toBe(false)
    expect(broker.core.objProviderSend(s.caller, "key")).toBeNull()
    expect(s.calls).toEqual([])
    const reason = binding ? "binding_changed" : "downgraded"
    expect(expiryRows(broker).map((row) => row.detail)).toEqual([{ home, op_id: a, key: "key", reason }])
    expect(await send()).toMatchObject({ id: expect.any(String) })
    expect(expiryRows(broker)).toHaveLength(1)
  })

test("forget expiry rolls back with its audit row and a late retry leaves the replacement alone", async () => {
  const s = await pendingForget()
  const { broker, send } = await s.start(otherHome)
  const core = broker.core
  core.objJobsDue = () => []
  const db = new Database(join(s.root, "relay.db"))
  cleanups.push(() => db.close())
  db.exec("CREATE TRIGGER no_expiry BEFORE INSERT ON audit WHEN NEW.event = 'provider_forget_expired' BEGIN SELECT RAISE(FAIL, 'audit unavailable'); END")
  s.clock.now++
  const expire = () => core.objFinishDone(s.id, s.caller, "key", a, "expired", "binding_changed")
  expect(expire).toThrow("audit unavailable")
  expect(core.objJobLive(s.id)).toBe(true)
  expect(core.objProviderSend(s.caller, "key")).toMatchObject({ state: "forget", job: s.id, op_id: a })
  expect(expiryRows(broker)).toEqual([])

  db.exec("DROP TRIGGER no_expiry")
  const result = await send()
  expect(expire()).toBe(false)
  const copy = core.objProviderSend(s.caller, "key")
  expect(copy).toMatchObject({ op_id: b, result })
  expect(core.objJobLive(copy!.job!)).toBe(true)
  expect(expiryRows(broker)).toHaveLength(1)
})

test("unknown capabilities never expire a pending forget even on a different target", async () => {
  const s = await pendingForget("old")
  s.clock.now++
  const { broker, send } = await s.start(null, async () => {
    throw new RelayError("unavailable", "offline")
  })
  await expect(send()).rejects.toMatchObject({ code: "unavailable" })
  expect(broker.core.objJobLive(s.id)).toBe(true)
  expect(broker.core.objProviderSend(s.caller, "key")?.job).toBe(s.id)
  expect(expiryRows(broker)).toEqual([])
  expect(s.calls).toEqual([])
})

test("an expired forget stays in backoff when a provider advertises another home but fails to start", async () => {
  const s = await pendingForget()
  const { broker } = await s.start(otherHome, async () => {
    throw new RelayError("unavailable", "offline")
  })
  expect(broker.core.objJobsDue()).toEqual([])
  s.clock.now++
  expect(broker.core.objJobLive(s.id)).toBe(true)
  expect(broker.core.objJobsDue()).toEqual([])
})

test("a pending forget finishes at its original home when the binding returns before the deadline", async () => {
  const s = await pendingForget()
  const changed = await s.start(otherHome)
  await expect(changed.send()).rejects.toMatchObject({ code: "unavailable" })
  await changed.broker.stop()
  const { broker, send } = await s.start()
  expect(await send()).toMatchObject({ id: expect.any(String) })
  expect(s.calls[0]).toEqual({ rpc: "provider_idem_store", home, caller: s.caller, key: "key", expected_op: a, result: null })
  expect(s.calls).toHaveLength(2)
  expect(broker.core.objJobLive(s.id)).toBe(false)
  expect(expiryRows(broker)).toEqual([])
})

for (const binding of [otherHome, null])
  test(`a stored copy releases the key on ${binding ? "a home change" : "downgrade to legacy"}`, async () => {
    const s = await providerTurns(async (_, method, p) => {
      if (method === "provider_send") {
        if (p.home === home) return plan(a)
        return { ...plan(a), state: "stored", result: { seq: 1, id: "msg_other", duplicate: true } }
      }
      if (method === "obj_chat_send") return { seq: 1, id: "msg_other", duplicate: true }
      if (method === "provider_idem_store") return { status: "stored" }
      if (method === "obj_chat_sent") return { ok: true }
      throw new RelayError("method_not_found", method)
    })
    const first = await s.send()
    const caller = s.broker.core.humanId()
    const copy = s.broker.core.objProviderSend(caller, "key")
    expect(copy).toMatchObject({ state: "stored", result: first })
    expect(copy?.job).toBeUndefined()
    await s.broker.stop()
    const reboot = await s.start(binding)
    expect(await reboot.send()).toEqual({ seq: 1, id: "msg_other" })
    expect(reboot.broker.core.objProviderSend(caller, "key")?.home ?? null).toBe(binding)
  })

test("a new provider target ignores old copies even when the home and operation IDs match", async () => {
  const s = await providerTurns(async (_, method) => {
    if (method === "provider_send") return { ...plan(a), state: "stored", result: { seq: 1, id: "msg_new", duplicate: true } }
    throw new RelayError("method_not_found", method)
  })
  const core = s.broker.core
  for (const state of ["planning", "planned", "stored"] as const) {
    core.objProviderSend(core.humanId(), "key", {
      target: "old",
      home,
      state,
      expires: s.clock.now + 86_400_000,
      ...(state === "planning" ? {} : { op_id: a }),
      ...(state === "stored" ? { result: { seq: 1, id: "msg_old" } } : {}),
    })
    expect(await s.send()).toEqual({ seq: 1, id: "msg_new" })
  }
})

test("a store job for an old home retires without dispatch", async () => {
  const finishes: unknown[] = []
  const s = await providerTurns(async (_, method, p) => {
    if (method === "provider_idem_store") finishes.push(p)
    throw new RelayError("unavailable", method)
  })
  const core = s.broker.core
  const caller = core.humanId()
  const target = core.objExternal!.binding!()!.target
  core.objQueueFinish(caller, "key", { target, home, op_id: a, state: "planned", expires: s.clock.now + 86_400_000 }, { seq: 1, id: "msg_a" })
  const id = core.objProviderSend(caller, "key")!.job!
  await s.broker.stop()
  const reboot = await s.start(otherHome)
  expect(reboot.broker.core.objJobLive(id)).toBe(false)
  expect(reboot.broker.core.objProviderSend(caller, "key")).toBeNull()
  expect(finishes).toEqual([])
})

test("a refused forget blocks reuse only until the recorded provider deadline", async () => {
  let sends = 0
  const expires = Date.now() + 42_000
  const s = await providerTurns(async (_, method, p) => {
    if (method === "provider_send") return ++sends === 1 ? { ...plan(a, null), expires_at: new Date(expires).toISOString() } : plan(b)
    if (method === "provider_idem_store") {
      if (p.result === null) throw new RelayError("invalid_params", "conflict")
      return { status: "stored" }
    }
    if (method === "obj_chat_unsend" || method === "obj_chat_sent") return { ok: true }
    throw new RelayError("method_not_found", method)
  })
  await expect(s.send()).rejects.toMatchObject({ code: "not_found" })
  const copy = s.broker.core.objProviderSend(s.broker.core.humanId(), "key")
  expect(copy).toMatchObject({ state: "forget", expires })
  expect(copy?.job).toBeUndefined()
  s.clock.now = expires - 1
  await expect(s.send()).rejects.toMatchObject({ code: "unavailable" })
  expect(sends).toBe(1)
  s.clock.now++
  expect(await s.send()).toMatchObject({ id: expect.any(String) })
  expect(sends).toBe(2)
})

test("a later plan proves expiry of a pending forget only on its original binding", async () => {
  const s = await providerTurns(async () => {
    throw new RelayError("unavailable", "offline")
  })
  const core = s.broker.core
  const caller = core.humanId()
  const target = core.objExternal!.binding!()!.target
  const expires = s.clock.now + 86_400_000
  core.objQueueFinish(caller, "key", { target, home, op_id: a, state: "planned", expires }, null)
  const id = core.objProviderSend(caller, "key")!.job!
  const observe = (home: string, now: number, destination = target) =>
    core.objProviderSend(caller, "other", { target: destination, home, op_id: b, state: "planned", expires: now + 86_400_000 })
  observe(otherHome, expires)
  observe(home, expires, "other")
  observe(home, expires - 1)
  expect(core.objJobLive(id)).toBe(true)
  expect(core.objProviderSend(caller, "key")?.job).toBe(id)
  observe(home, expires)
  expect(core.objJobLive(id)).toBe(false)
  expect(core.objProviderSend(caller, "key")).toBeNull()
})
