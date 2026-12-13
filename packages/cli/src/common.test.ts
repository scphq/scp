import { afterAll, describe, expect, spyOn, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { createServer } from "node:net"
import { CONNECT_BUDGET_MS, RelayClient, socketPath } from "@scp-dev/broker"
import { BROKER_STOPPING, checkBrokerReplay, RelayError } from "@scp-dev/core"
import { localClient, open, openCommand, type Opened, PS_UNREAD } from "./common"
import { runVerb } from "./main"

const dirs: string[] = []
afterAll(() => {
  for (const dir of dirs) rmSync(dir, { recursive: true, force: true })
})

type Request = { id: number; method: string; params: object }

/** open() as `--as x`, then run once. Each request gets a result, a refusal, or EOF. */
async function scripted(
  answer: (connection: number, request: Request) => string | object | undefined,
  run: (opened: Opened) => Promise<unknown>,
  endpoint = (_at: number) => "one",
) {
  /** short enough for the socket to sit inside it */
  const dir = mkdtempSync("/tmp/scp-open-")
  dirs.push(dir)
  let connections = 0
  const server = createServer((socket) => {
    const connection = ++connections
    let buffer = ""
    socket.on("error", () => {})
    socket.on("data", (chunk) => {
      buffer += chunk
      for (let at = buffer.indexOf("\n"); at >= 0; at = buffer.indexOf("\n")) {
        const request = JSON.parse(buffer.slice(0, at)) as Request
        buffer = buffer.slice(at + 1)
        const answerForCall = answer(connection, request)
        if (answerForCall === "EOF") return socket.end()
        const reply =
          typeof answerForCall !== "string"
            ? {
                result:
                  answerForCall ??
                  (request.method === "hello"
                    ? {
                        endpoint: { id: endpoint(connection), kind: "agent", address: "local/x" },
                        broker: { socket: "s", pid: 1, policy: { state: "open", file: "f" } },
                      }
                    : { ok: true }),
              }
            : { error: { code: -32000, message: answerForCall, data: { code: "unauthorized" } } }
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id: request.id, ...reply })}\n`)
      }
    })
  })
  await new Promise<void>((done, fail) => server.once("error", fail).listen(socketPath(dir), done))
  const before = process.env.SCP_DIR
  process.env.SCP_DIR = dir
  try {
    const opened = await open("whoami", { as: "x", harness: "cli" }, dir, false, { keys: [], self: [], unread: true })
    try {
      return { result: await run(opened), connections }
    } finally {
      opened.client.close()
    }
  } catch (error) {
    return { error, connections }
  } finally {
    if (before === undefined) delete process.env.SCP_DIR
    else process.env.SCP_DIR = before
    server.close()
  }
}

function opened(refusals: string[]) {
  return scripted(
    (connection) => refusals[connection - 1],
    async ({ me }) => me?.address,
  )
}

async function stubCommand(answer: (connection: number, method: string, params: Record<string, unknown>) => object) {
  let connections = 0
  const connect = async () => {
    const at = ++connections
    return Object.assign(new RelayClient(), {
      close() {},
      async request(method: string, params: Record<string, unknown>) {
        return method === "hello" ? {} : answer(at, method, params)
      },
    })
  }
  const { client } = await openCommand(connect, { observe: true })
  return { client, me: null, broker: null, where: "local", bound: null }
}

describe("open() against a stopping broker", () => {
  test("only the reconnect shares one deadline across dialing and hello", async () => {
    const timer = spyOn(globalThis, "setTimeout")
    let attempts = 0
    const connect = async () => {
      const at = ++attempts
      return Object.assign(new RelayClient(), {
        close() {},
        async request(method: string) {
          if (at === 1 && method === "list") throw new RelayError("unauthorized", BROKER_STOPPING)
          return {}
        },
      })
    }
    try {
      const opened = await openCommand(connect, { observe: true })
      const budgets = () => timer.mock.calls.filter(([, ms]) => ms === CONNECT_BUDGET_MS)
      expect(budgets()).toHaveLength(0)
      await opened.client.request("list")
      expect(budgets()).toHaveLength(1)
      opened.client.close()
    } finally {
      timer.mockRestore()
    }
  })

  test("a replacement leaves the old connection open for an outstanding write", async () => {
    let closed = false
    let release!: () => void
    const pending = new Promise<void>((done) => (release = done))
    let attempts = 0
    const connect = async () => {
      const at = ++attempts
      return Object.assign(new RelayClient(), {
        close() {
          if (at === 1) closed = true
        },
        async request(method: string) {
          if (at === 1 && method === "list") throw new RelayError("unauthorized", BROKER_STOPPING)
          if (method === "link_accept") {
            await pending
            return { at, closed }
          }
          return { at }
        },
      })
    }
    const { client } = await openCommand(connect, { observe: true })
    try {
      const write = client.request("link_accept")
      expect(await client.request("list")).toEqual({ at: 2 })
      release()
      expect(await write).toEqual({ at: 1, closed: false })
      expect(closed).toBe(true)
    } finally {
      release()
      client.close()
    }
  })

  test("a hello the broker refuses while it stops is asked again on a new connection", async () => {
    expect(await opened([BROKER_STOPPING])).toEqual({ result: "local/x", connections: 2 })
  })

  test("it connects again once: a second stopping refusal is reported as it came, with no hint at the claim", async () => {
    const twice = await opened([BROKER_STOPPING, BROKER_STOPPING, BROKER_STOPPING])
    expect(twice.connections).toBe(2)
    expect(twice.error).toBeInstanceOf(RelayError)
    expect(twice.error).toMatchObject({ code: "unauthorized", message: BROKER_STOPPING })
  })

  test("any other unauthorized hello is reported from the first connection, as before", async () => {
    const refused = await opened(["grant refused: grant invalid"])
    expect(refused.connections).toBe(1)
    expect(refused.error).toMatchObject({ code: "unauthorized", message: `grant refused: grant invalid; ${PS_UNREAD}` })
  })

  test("a lost read and a keyed write repeat only the affected request with the same hello and key", async () => {
    const seen: [number, string, object][] = []
    let runs = 0
    const result = await scripted(
      (at, { method, params }) => {
        seen.push([at, method, params])
        if ((at === 1 && method === "list") || (at === 2 && method === "obj_create")) return "EOF"
        return undefined
      },
      async ({ client }) => {
        runs++
        await client.request("status", { state: "working" })
        await client.request("list")
        return client.request("obj_create", { title: "title", client_id: "one" })
      },
    )
    expect(result).toEqual({ connections: 3, result: { ok: true } })
    expect(runs).toBe(1)
    const hello = seen[0]![2]
    const keyed = { title: "title", client_id: "one" }
    expect(seen).toEqual([
      [1, "hello", hello],
      [1, "status", { state: "working" }],
      [1, "list", {}],
      [2, "hello", hello],
      [2, "list", {}],
      [2, "obj_create", keyed],
      [3, "hello", hello],
      [3, "obj_create", keyed],
    ])
  })

  test("a stopping refusal retries even a typed mutation once, and any other denial fails at once", async () => {
    for (const [failures, expected] of [
      [[BROKER_STOPPING], { result: { ok: true }, connections: 2 }],
      [[BROKER_STOPPING, BROKER_STOPPING], { error: { message: BROKER_STOPPING }, connections: 2 }],
      [["denied"], { error: { message: "denied" }, connections: 1 }],
    ] as const) {
      const result = await scripted(
        (at, { method }) => (method === "hello" ? undefined : failures[at - 1]),
        ({ client, broker }) => localClient(client, broker, "rules").rulesWiden({ endpoint: "x", in: ["*"] }),
      )
      expect(result).toMatchObject(expected)
    }
  })

  test("a stopping refusal retries a list but may follow a stored ask", async () => {
    for (const [method, params] of [
      ["list", {}],
      ["ask", { wait_s: 30 }],
      ["ask", { wait_s: 30, client_id: "one" }],
    ] as const) {
      const result = await scripted(
        (at, request) => (at === 1 && request.method === method ? BROKER_STOPPING : undefined),
        ({ client }) => client.request(method, params),
      )
      if (method === "ask" && !("client_id" in params)) {
        expect(result.connections).toBe(1)
        expect(result.error).toMatchObject({ message: expect.stringContaining("message may have been sent, but the wait was interrupted") })
      } else {
        expect(result).toEqual({ connections: 2, result: { ok: true } })
      }
    }
  })

  test("a final stopping refusal reports an interrupted wait and includes the message id when known", async () => {
    for (const [method, params] of [
      ["ask", { client_id: "one", wait_s: 30 }],
      ["ask_wait", { id: "msg_1", wait_s: 30 }],
    ] as const) {
      const result = await scripted(
        (_, request) => (request.method === method ? BROKER_STOPPING : undefined),
        ({ client }) => client.request(method, params),
      )
      expect(result.connections).toBe(2)
      const message = (result.error as Error).message
      expect(message).toContain("wait was interrupted")
      expect(message).toContain(method === "ask_wait" ? "msg_1 was sent" : "message may have been sent")
    }
  })

  for (const verb of ["send", "ask", "reply"]) {
    test(`${verb} keeps a fresh key through a lost answer`, async () => {
      const keys = new Set<string>()
      for (let i = 0; i < 2; i++) {
        const writes: Record<string, unknown>[] = []
        const opened = await stubCommand((at, method, params) => {
          if (method === "message") return { message: { id: "msg_1", thread: "thread", from: { address: "local/y" } } }
          expect(method).toBe(verb === "ask" ? "ask" : "send")
          writes.push({ ...params })
          if (at === 1) throw new Error("lost answer")
          throw new RelayError("unauthorized", "denied")
        })
        try {
          const target = verb === "reply" ? "msg_1" : "y"
          await expect(runVerb(opened, verb, {}, [target, "hi"], "/")).rejects.toThrow("denied")
        } finally {
          opened.client.close()
        }
        expect(writes).toHaveLength(2)
        expect(writes[1]).toEqual(writes[0])
        expect(writes[0]!.client_id).toBeString()
        keys.add(writes[0]!.client_id as string)
      }
      expect(keys.size).toBe(2)
    })
  }

  test("ack reports an unknown total only when a page lost its answer", async () => {
    for (const json of [false, true]) {
      for (const lost of [true, false]) {
        let page = 0
        const opened = await stubCommand((at, method) => {
          if (method === "inbox") return { messages: ++page <= 2 ? [{ seq: page }] : [] }
          if (at === 1) throw lost ? new Error("lost answer") : new RelayError("unauthorized", BROKER_STOPPING)
          return { acked: page === 1 ? 0 : 1 }
        })
        const output = spyOn(process.stdout, "write").mockImplementation(() => true)
        try {
          expect(await runVerb(opened, "ack", { all: true, json }, [], "/")).toBe(0)
          const line = String(output.mock.calls[0]![0]).trim()
          if (json) expect(JSON.parse(line)).toEqual({ acked: lost ? null : 1 })
          else expect(line).toBe(lost ? "acked (count unknown after retry)" : "1 acked")
        } finally {
          output.mockRestore()
          opened.client.close()
        }
      }
    }
  })

  test("the core replay policy distinguishes idempotent writes from counters, audits and notifications", () => {
    const lost = new Error("lost answer")
    for (const method of ["ack", "injected", "peek_set"]) expect(() => checkBrokerReplay(method, {}, lost)).not.toThrow()
    for (const method of ["status", "title", "rules_set"]) expect(() => checkBrokerReplay(method, {}, lost)).toThrow("outcome is unknown")
    for (const params of [{ push: true }, { stop: true }]) expect(() => checkBrokerReplay("injected", params, lost)).toThrow("outcome is unknown")
  })

  test("a lost peek answer cannot spend a second peek", async () => {
    const result = await scripted(
      (at, { method }) => (at === 1 && method === "peek" ? "EOF" : undefined),
      ({ client }) => client.request("peek", { endpoint: "y" }),
    )
    expect(result.connections).toBe(1)
    expect(result.error).toMatchObject({ message: expect.stringContaining("outcome is unknown") })
  })

  test("a key cannot deduplicate a write under a different endpoint", async () => {
    let applied = 0
    const result = await scripted(
      (_, { method }) => {
        if (method === "hello") return undefined
        applied++
        return "EOF"
      },
      ({ client }) => client.request("send", { client_id: "one" }),
      (at) => `ep-${at}`,
    )
    expect(result.connections).toBe(2)
    expect(result.error).toMatchObject({ message: expect.stringContaining("same endpoint") })
    expect(applied).toBe(1)
  })

  test("a lost answer never repeats an unkeyed mutation or treats an ignored key as deduplication", async () => {
    for (const [method, params] of [
      ["link_accept", { id: "request" }],
      ["send", { body: "hi" }],
      ["send", { body: "hi", client_id: "\u200b" }],
      ["group", { action: "add", client_id: "ignored" }],
      ["inbox", { offer: true }],
      ["obj_update", { client_id: "" }],
    ] as const) {
      let applied = 0
      const result = await scripted(
        (_, request) => {
          if (request.method === "hello") return undefined
          applied++
          return "EOF"
        },
        ({ client }) => client.request(method, params),
      )
      expect(result.error).toMatchObject({ message: expect.stringContaining("outcome is unknown") })
      expect(applied).toBe(1)
    }
  })

  test("a dropped answer after a stopping refusal leaves the outcome unknown", async () => {
    const result = await scripted(
      (at, { method }) => (method === "hello" ? undefined : at === 1 ? BROKER_STOPPING : "EOF"),
      ({ client }) => client.request("link_accept", { id: "request" }),
    )
    expect(result.connections).toBe(2)
    expect(result.error).toMatchObject({ message: expect.stringContaining("outcome is unknown") })
  })
})
