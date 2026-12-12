import assert from "node:assert/strict"
import { once } from "node:events"
import { existsSync, mkdtempSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs"
import { createConnection, createServer, Server, type Socket } from "node:net"
import { tmpdir } from "node:os"
import { dirname, join } from "node:path"
import { test } from "node:test"
import { setImmediate as tick } from "node:timers/promises"
import { brokerNode } from "../../conformance/src/environment"
import { brokerLockHeld } from "./lock"
import { type Broker, type BrokerOptions, startBroker } from "./server"
import { Conn } from "./socket"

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
      const chunks: Buffer[] = []
      client.on("data", (chunk: Buffer) => chunks.push(chunk))
      const closed = once(client, "close")
      const write = Conn.prototype.write
      let connection!: Conn<unknown>
      Conn.prototype.write = function (bytes) {
        connection = this
        return write.call(this, bytes)
      }
      try {
        await once(client, "connect")
        client.write(line(1, "hello", { protocol: "scp/1", observe: true }))
        await once(client, "data")
        client.pause()
        const hook = { args: [], payload: {}, env: {}, origin: Date.now(), ends: Date.now() + 15_000, ppid: process.pid, procs: [] }
        client.write([2, 3, 4].map((id) => line(id, "hook", hook)).join(""))
        await held.promise
        assert(connection.socket.writableNeedDrain)
        await run(broker, client, connection, resume.resolve)
        client.resume()
        await closed
        const frames = Buffer.concat(chunks)
          .toString()
          .split("\n")
          .slice(0, -1)
          .map((text) => JSON.parse(text))
        const ids = frames.map((frame) => frame.id)
        if (mode === "stalled") return assert.deepEqual(ids, [1])
        assert.deepEqual(ids, mode === "eof" ? [1, 2, 3, 4] : [1, 2, 3, 4, null])
        assert.equal(frames[1].result.stdout.length, large.length)
        assert.equal(frames[2].result.stdout.length, large.length)
        assert.equal(frames[3].result.stdout, "last")
        if (frames.length === 5) assert.equal(frames[4].error.data.code, "too_large")
      } finally {
        resume.resolve()
        Conn.prototype.write = write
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
    const grace = Promise.withResolvers<void>()
    broker.judge.settled = () => grace.promise
    try {
      const stopping = broker.stop()
      client.write("x".repeat(300 * 1024))
      release()
      await ending.promise
      grace.resolve()
      client.resume()
      await stopping
    } finally {
      grace.resolve()
    }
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
