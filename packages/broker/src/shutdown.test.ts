import assert from "node:assert/strict"
import { once } from "node:events"
import { existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { createConnection, createServer, Server, type Socket } from "node:net"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { test } from "node:test"
import { setImmediate as tick } from "node:timers/promises"
import { brokerNode } from "../../conformance/src/environment"
import { RelayClient } from "./client"
import { brokerLockHeld } from "./lock"
import { MAX_LINE } from "./ndjson"
import { type Broker, type BrokerOptions, startBroker } from "./server"
import { Conn } from "./socket"
import { openDatabase } from "./sqlite"

if (process.versions.bun && brokerNode) {
  const node = brokerNode === "1" ? "node" : brokerNode
  const { test } = await import("bun:test")
  test("broker shutdown under Node", async () => {
    const build = await Bun.build({ entrypoints: [import.meta.path], target: "node", conditions: ["bun"], external: ["bun:test"] })
    const child = Bun.spawn([node, "--input-type=module"], {
      stdin: build.outputs[0]!,
      stdout: "pipe",
      stderr: "pipe",
    })
    const [exit, out, err] = await Promise.all([child.exited, child.stdout.text(), child.stderr.text()])
    assert.equal(exit, 0, out + err)
  }, 30_000)
}

async function fixture(options: Partial<BrokerOptions>, run: (broker: Broker, lock: string) => Promise<void>) {
  const root = mkdtempSync(join(tmpdir(), "relay-stop-"))
  const dir = join(root, "state")
  const broker = await startBroker({ dir, idleMs: 0, env: { XDG_CONFIG_HOME: join(root, "config") }, policyPath: join(root, "policy.json"), ...options })
  try {
    await run(broker, join(dir, "broker.lock"))
  } finally {
    await broker.stop()
    rmSync(root, { recursive: true, force: true })
  }
}

const large = "x".repeat(1_200_000)

function line(id: number, method: string, params: object = {}) {
  return `${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`
}

/** The broker side of this client's connection, captured on the hello reply. */
async function hello(client: Socket, params: object) {
  const chunks: Buffer[] = []
  client.on("data", (chunk: Buffer) => chunks.push(chunk))
  const closed = once(client, "close")
  const replies = async () => {
    await closed
    return Buffer.concat(chunks)
      .toString()
      .split("\n")
      .slice(0, -1)
      .map((text) => JSON.parse(text))
  }
  const write = Conn.prototype.write
  let connection!: Conn<{ endpoint?: string; inFlight: number; queue: string[]; queueHead: number }>
  Conn.prototype.write = function (bytes) {
    connection = this
    return write.call(this, bytes)
  }
  try {
    client.write(line(1, "hello", { protocol: "scp/1", ...params }))
    await once(client, "data")
    return { connection, replies }
  } finally {
    Conn.prototype.write = write
  }
}

function lastReceived(lock: string, endpoint: string) {
  const db = openDatabase(join(dirname(lock), "relay.db"))
  try {
    const [row] = db.all<{ last_received_at: number | null }>("SELECT last_received_at FROM endpoints WHERE id = ?", endpoint)
    return row!.last_received_at
  } finally {
    db.close()
  }
}

type Page = { messages: { body: { text: string } }[] }
const texts = (result: Page) => result.messages.map((m) => m.body.text)

for (const poll of ["stop_wait", "gather", "inject", "inbox", "ask_wait"]) {
  test(`write EOF during ${poll} leaves deliveries for the next reader`, async () => {
    await fixture({}, async (broker, lock) => {
      const main = await RelayClient.connect(broker.socket)
      const worker = await RelayClient.connect(broker.socket)
      const client = createConnection(broker.socket)
      try {
        const { token, endpoint } = await main.hello({ claim: { handle: "main" } })
        const grant = await main.grant({ name: "worker", spawn: true })
        await worker.hello({ claim: { handle: "worker", grant: grant.token } })
        if (poll === "gather") {
          await main.grant({ name: "second", spawn: true })
          await worker.request("send", { to: "main", body: "before" })
          broker.core.send(broker.core.humanId(), { to: "main", body: "other" }, { tty: true })
        }
        const ask = poll === "ask_wait" ? await main.request<{ id: string }>("ask", { to: "worker", body: "question" }) : undefined
        const { connection, replies } = await hello(client, { resume: token })
        const params = poll === "gather" ? { prompts: 0 } : poll === "inbox" ? { offer: true } : { id: ask?.id }
        const read = once(connection.socket, "data")
        client.write(line(2, poll === "gather" ? "stop_wait" : poll, { wait_s: 30, ...params }))
        await read
        const eof = once(connection.socket, "end")
        client.end()
        await eof
        await worker.request("send", { to: "main", body: "after", ...(ask ? { kind: "reply", reply_to: ask.id } : {}) })
        if (poll === "gather") await main.request("prompted")
        const [, reply] = await replies()

        assert.equal(lastReceived(lock, endpoint!.id), null, "the ended poll marked a delivery received")
        assert.equal(reply.id, 2)
        if (ask) assert.equal(reply.result.pending, true)
        else {
          assert.equal(reply.result.hold, null)
          assert.deepEqual(texts(reply.result), [])
          if (poll === "gather") {
            assert.deepEqual(reply.result.offered, [])
            assert.equal(reply.result.more, 1)
            assert.equal(reply.result.others, 1)
            assert.equal(reply.result.others_shown, undefined)
          }
        }
        const next = await main.request<Page>("inbox", { offer: true })
        assert.deepEqual(texts(next), poll === "gather" ? ["before", "other", "after"] : ["after"])
      } finally {
        client.destroy()
        main.close()
        worker.close()
      }
    })
  })
}

test("a pipelined stop_wait with wait_s zero still takes messages after write EOF", async () => {
  await fixture({ maxPending: 1 }, async (broker, lock) => {
    const main = await RelayClient.connect(broker.socket)
    const worker = await RelayClient.connect(broker.socket)
    const client = createConnection(broker.socket)
    try {
      const { token, endpoint } = await main.hello({ claim: { handle: "main" } })
      const grant = await main.grant({ name: "worker", spawn: true })
      await worker.hello({ claim: { handle: "worker", grant: grant.token } })
      await worker.request("send", { to: "main", body: "ready" })
      const { connection, replies } = await hello(client, { resume: token })
      // Let EOF reach the waiting inbox while stop_wait is still queued behind it.
      connection.socket.on("data", () => connection.resume())
      client.end(line(2, "inbox", { after: Number.MAX_SAFE_INTEGER, wait_s: 30 }) + line(3, "stop_wait", { wait_s: 0 }))
      const [, inbox, stop] = await replies()
      assert.deepEqual(inbox.result.messages, [])
      assert.deepEqual(texts(stop.result), ["ready"])
      assert.ok(stop.result.hold, "the non-waiting stop did not hold the message")
      assert.deepEqual(stop.result.offered, [stop.result.messages[0].seq])
      assert.notEqual(lastReceived(lock, endpoint!.id), null)
      assert.deepEqual((await main.stopWait()).messages, [])
    } finally {
      client.destroy()
      main.close()
      worker.close()
    }
  })
})

const key = `pid:${process.pid}:start`
const claim = { handle: "main", harness: "claude-code", process: key, session: key, harness_session: "session", derived: true }

for (const method of ["stop_wait", "inbox"]) {
  test(`supersession skips a queued zero-wait ${method} and leaves the message for the next reader`, async () => {
    await fixture({ maxPending: 1 }, async (broker, lock) => {
      const worker = await RelayClient.connect(broker.socket)
      const next = await RelayClient.connect(broker.socket)
      const client = createConnection(broker.socket)
      try {
        const { connection, replies } = await hello(client, { instance: "first", claim })
        const grant = broker.core.grant({ kind: "endpoint", id: connection.data.endpoint!, auth: "session" }, { name: "worker", spawn: true })
        await worker.hello({ claim: { handle: "worker", grant: grant.token } })
        await worker.request("send", { to: "main", body: "ready" })
        const queued = line(3, method, method === "inbox" ? { wait_s: 0, offer: true } : { wait_s: 0 })
        client.write(line(2, "inbox", { after: Number.MAX_SAFE_INTEGER, wait_s: 30 }) + queued)
        while (connection.data.queueHead === connection.data.queue.length) await once(connection.socket, "data")
        assert.equal(connection.data.inFlight, 1)

        const { endpoint } = await next.hello({ instance: "second", claim })
        const frames = await replies()
        assert.deepEqual(
          frames.map((frame) => frame.id ?? frame.method),
          [1, "superseded"],
        )
        assert.equal(lastReceived(lock, endpoint!.id), null, "the queued request marked a delivery received")
        assert.deepEqual(texts(await next.request<Page>("inbox", { offer: true })), ["ready"])
      } finally {
        client.destroy()
        worker.close()
        next.close()
      }
    })
  })
}

for (const poll of ["inject", "inbox"]) {
  test(`a superseded ${poll} poll leaves a delivery before close for the next reader`, async () => {
    await fixture({}, async (broker, lock) => {
      const sender = await RelayClient.connect(broker.socket)
      const next = await RelayClient.connect(broker.socket)
      const client = createConnection({ path: broker.socket, allowHalfOpen: true })
      try {
        await sender.hello({ claim: { handle: "sender" } })
        const { connection, replies } = await hello(client, { instance: "first", claim })
        const read = once(connection.socket, "data")
        client.write(line(2, poll, { wait_s: 30, ...(poll === "inbox" ? { offer: true } : {}) }))
        await read
        assert.equal(connection.data.inFlight, 1)
        const ended = once(client, "end")
        const { endpoint } = await next.hello({ instance: "second", claim })
        await ended
        assert.equal(connection.data.inFlight, 0, "supersession did not wake the poll")
        await sender.request("send", { to: "main", body: "after" })
        assert(!connection.socket.destroyed)
        assert.equal(lastReceived(lock, endpoint!.id), null, "the superseded poll marked a delivery received")
        assert.deepEqual(texts(await next.request<Page>("inbox", { offer: true })), ["after"])
        client.end()
        const frames = await replies()
        assert.deepEqual(
          frames.map((frame) => frame.id ?? frame.method),
          [1, "superseded"],
        )
      } finally {
        client.destroy()
        sender.close()
        next.close()
      }
    })
  })
}

test("write EOF during a provider poll returns the current page without waiting for the provider", async () => {
  const polled = Promise.withResolvers<void>()
  const release = Promise.withResolvers<void>()
  const page = { messages: [], state: "ready" }
  let calls = 0
  await fixture(
    {
      objectivesProvider: {
        name: "test",
        capabilities: () => ["objectives.chat"],
        limits: () => ({}),
        async call(_caller, method) {
          if (method === "obj_chat_messages" && ++calls === 2) {
            polled.resolve()
            await release.promise
          }
          return page
        },
      },
    },
    async (broker) => {
      const client = createConnection(broker.socket)
      try {
        const { replies } = await hello(client, { human: true })
        client.write(line(2, "obj_chat_messages", { chat: "test", wait_s: 30 }))
        await polled.promise
        client.end()
        const frames = await replies()
        assert.equal(frames.length, 2, "the current page was lost at EOF")
        assert.deepEqual(frames[1].result, page)
      } finally {
        release.resolve()
        client.destroy()
      }
    },
  )
})

/** Two replies larger than the socket buffer, with one more request held in its handler. */
async function paused(
  mode: "oversized" | "eof" | "stalled",
  run: (broker: Broker, client: Socket, connection: Conn<unknown>, release: () => void) => Promise<void>,
) {
  const held = Promise.withResolvers<void>()
  const resume = Promise.withResolvers<void>()
  let calls = 0
  await fixture(
    {
      maxPending: 1,
      hook: async () => {
        if (++calls === 3) {
          held.resolve()
          await resume.promise
        }
        return { exit: 0, stdout: calls === 3 ? "last" : large }
      },
    },
    async (broker) => {
      const client = createConnection(broker.socket)
      try {
        await once(client, "connect")
        const { connection, replies } = await hello(client, { observe: true })
        client.pause()
        const hook = { args: [], payload: {}, env: {}, origin: Date.now(), ends: Date.now() + 15_000, ppid: process.pid, procs: [] }
        client.write([2, 3, 4].map((id) => line(id, "hook", hook)).join(""))
        await held.promise
        assert(connection.socket.writableNeedDrain)
        await run(broker, client, connection, resume.resolve)
        client.resume()
        const frames = await replies()
        const ids = frames.map((frame) => frame.id)
        if (mode === "stalled") return assert.deepEqual(ids, [1])
        assert.deepEqual(ids, mode === "eof" ? [1, 2, 3, 4] : [1, 2, 3, 4, null])
        assert.equal(frames[1].result.stdout.length, large.length)
        assert.equal(frames[2].result.stdout.length, large.length)
        assert.equal(frames[3].result.stdout, "last")
        if (frames.length === 5) assert.equal(frames[4].error.data.code, "too_large")
      } finally {
        resume.resolve()
        client.destroy()
      }
    },
  )
}

test("an oversized line during pending grace drains every reply and the refusal", async () => {
  await paused("oversized", async (broker, client, connection, release) => {
    const ending = Promise.withResolvers<void>()
    const end = connection.end.bind(connection)
    connection.end = () => {
      end()
      ending.resolve()
    }
    const consumed = Promise.withResolvers<void>()
    let bytes = 0
    connection.socket.on("data", (chunk: Buffer) => {
      bytes += chunk.length
      if (bytes > MAX_LINE) consumed.resolve()
    })
    client.write("x".repeat(MAX_LINE + 1))
    await consumed.promise
    const stopping = broker.stop()
    release()
    await ending.promise
    client.resume()
    await stopping
  })
})

test("write EOF finishes accepted work and drains the queued replies", async () => {
  await paused("eof", async (_broker, client, { socket }, release) => {
    const eof = once(socket, "end")
    client.end()
    await eof
    release()
  })
})

test("a reader stalled after write EOF is cut at the drain deadline", async () => {
  await paused("stalled", async (_broker, client, { socket }, release) => {
    const closed = once(socket, "close")
    const began = Date.now()
    client.end()
    release()
    const timer = setTimeout(() => client.resume(), 4000)
    await closed
    clearTimeout(timer)
    const elapsed = Date.now() - began
    assert(elapsed >= 1900 && elapsed < 4000, `cut after ${elapsed} ms`)
  })
})

for (const failing of [false, true]) {
  test(`a successor keeps its socket and lock when the previous listener ${failing ? "fails to close" : "closes"}`, async () => {
    await fixture({}, async (broker, lock) => {
      const bound = join(dirname(broker.socket), "next.sock")
      const successor = createServer((socket) => socket.end("successor"))
      successor.listen(bound)
      await once(successor, "listening")
      const content = `${process.pid}:${Math.floor(Date.now() / 1000) + 1}`
      const close = Server.prototype.close
      let previous: Server | undefined
      let survivedClose = false
      Server.prototype.close = function () {
        previous = this
        renameSync(bound, broker.socket)
        writeFileSync(`${lock}.next`, content)
        renameSync(`${lock}.next`, lock)
        if (failing) throw new Error("no close")
        const result = close.call(this)
        survivedClose = existsSync(broker.socket)
        return result
      }
      try {
        await broker.stop()
        assert(previous)
        if (!failing) assert(survivedClose, "listener.close removed the successor's socket")
        assert(existsSync(broker.socket), "the previous listener removed the successor's socket")
        const probe = createConnection(broker.socket)
        const [received] = await once(probe, "data")
        assert.equal(received.toString(), "successor")
        assert.equal(readFileSync(lock, "utf8"), content)
        assert(brokerLockHeld(lock))
      } finally {
        Server.prototype.close = close
        if (failing) previous?.close()
        successor.close()
      }
    })
  })
}

test("a failed stop observes logger rejection and never waits on the logger", async () => {
  const unhandled: unknown[] = []
  const record = (error: unknown) => unhandled.push(error)
  process.on("unhandledRejection", record)
  try {
    for (const rejects of [true, false]) {
      const blocked = Promise.withResolvers<void>()
      const lines: string[] = []
      const log = async (line: string) => {
        lines.push(line)
        if (rejects) throw new Error("logger rejected")
        await blocked.promise
      }
      await fixture({ log }, async (broker, lock) => {
        const client = createConnection(broker.socket)
        await once(client, "connect")
        client.write(line(1, "hello", { protocol: "scp/1", observe: true }))
        await once(client, "data")
        broker.judge.settled = () => {
          throw new Error("no settle")
        }
        try {
          const stopped = broker.stop()
          await tick()
          assert.equal(existsSync(lock), false)
          assert.equal(existsSync(broker.socket), false)
          assert.deepEqual(lines, ["relay broker: the stop did not run to its end: no settle"])
          await stopped
        } finally {
          blocked.resolve()
          client.destroy()
        }
      })
    }
    assert.deepEqual(unhandled, [])
  } finally {
    process.off("unhandledRejection", record)
  }
})
