import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { join, resolve } from "node:path"
import { type Broker, startBroker } from "@scp-dev/broker"
import { OBJ_PARTS } from "@scp-dev/core"
import { swarmBinary } from "./test-setup"

setDefaultTimeout(30_000)

const entry = join(import.meta.dir, "cli.ts")
const root = mkdtempSync(join(process.env.HOME!, "objcaps-"))
const dir = join(root, "relay")
const asked: string[] = []
let broker: Broker

beforeAll(async () => {
  broker = await startBroker({
    dir,
    idleMs: 0,
    policyPath: join(root, "policy.json"),
    log: () => {},
    objectivesProvider: {
      name: "no-wake",
      capabilities: () => OBJ_PARTS.filter((part) => part !== "objectives.wake"),
      limits: () => ({}),
      call: async (_caller, method) => {
        asked.push(method)
        return {}
      },
    },
  })
})
afterAll(async () => {
  await broker.stop()
  rmSync(root, { recursive: true, force: true })
})

const engines: [string, string[], Record<string, string>][] = [
  ["ts", [process.execPath, "--no-env-file", entry], { SCP_NATIVE: "0" }],
  ...(swarmBinary ? [["native", [resolve(swarmBinary)], { SCP_NATIVE: "1" }] as [string, string[], Record<string, string>]] : []),
]

describe.each(engines)("obj wake on a broker without objectives.wake (%s)", (_name, command, extra) => {
  test("is refused before it reaches the broker", async () => {
    const run = Bun.spawn([...command, "--human", "obj", "wake", "SCP-1"], {
      env: { ...(process.env as Record<string, string>), SCP_DIR: dir, ...extra },
      stdin: "ignore",
      stdout: "pipe",
      stderr: "pipe",
    })
    const [code, stderr] = await Promise.all([run.exited, new Response(run.stderr).text()])
    expect(code).not.toBe(0)
    expect(stderr).toContain("objectives.wake")
    expect(asked).not.toContain("obj_wake")
  })
})
