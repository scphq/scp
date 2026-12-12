import { afterAll, describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { createServer } from "node:net"
import { socketPath } from "@scp-dev/broker"
import { BROKER_STOPPING, RelayError } from "@scp-dev/core"
import { open, PS_UNREAD } from "./common"

const dirs: string[] = []
afterAll(() => {
  for (const dir of dirs) rmSync(dir, { recursive: true, force: true })
})

/**
 * open() as `--as x` against a broker that refuses the hello of its first connections `unauthorized` with `refusals`, one each, and answers
 * the next with a bound agent: what open() gave, and how many connections it made
 */
async function opened(refusals: string[]): Promise<{ address?: string | undefined; error?: unknown; connections: number }> {
  /** short enough for the socket to sit inside it */
  const dir = mkdtempSync("/tmp/scp-open-")
  dirs.push(dir)
  let connections = 0
  const server = createServer((socket) => {
    const refusal = refusals[connections++]
    let buffer = ""
    socket.on("error", () => {})
    socket.on("data", (chunk) => {
      buffer += chunk
      for (let at = buffer.indexOf("\n"); at >= 0; at = buffer.indexOf("\n")) {
        const { id } = JSON.parse(buffer.slice(0, at)) as { id: number }
        buffer = buffer.slice(at + 1)
        const answer =
          refusal === undefined
            ? { result: { endpoint: { kind: "agent", address: "local/x" }, broker: { socket: "s", pid: 1, policy: { state: "open", file: "f" } } } }
            : { error: { code: -32000, message: refusal, data: { code: "unauthorized" } } }
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, ...answer })}\n`)
      }
    })
  })
  await new Promise<void>((done, fail) => server.once("error", fail).listen(socketPath(dir), done))
  const before = process.env.SCP_DIR
  process.env.SCP_DIR = dir
  try {
    const { client, me } = await open("whoami", { as: "x", harness: "cli" }, dir, false, { keys: [], self: [], unread: true })
    client.close()
    return { address: me?.address, connections }
  } catch (error) {
    return { error, connections }
  } finally {
    if (before === undefined) delete process.env.SCP_DIR
    else process.env.SCP_DIR = before
    server.close()
  }
}

describe("open() against a stopping broker", () => {
  test("a hello the broker refuses while it stops is asked again on a new connection", async () => {
    expect(await opened([BROKER_STOPPING])).toEqual({ address: "local/x", connections: 2 })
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
})
