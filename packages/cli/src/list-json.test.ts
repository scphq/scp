import { Database } from "bun:sqlite"
import { afterAll, beforeAll, expect, setDefaultTimeout, test } from "bun:test"
import { spawn } from "node:child_process"
import { mkdtempSync, readFileSync, rmSync } from "node:fs"
import { join } from "node:path"
import { type Broker, startBroker } from "@scp-dev/broker"
import { ensureBuilt } from "./testing/fixtures"

setDefaultTimeout(60_000)

const ROWS = 6000
const entry = join(import.meta.dir, "cli.ts")
const node = Bun.which("node")
let root: string
let broker: Broker

beforeAll(async () => {
  root = mkdtempSync(join(process.env.HOME!, "list-json-"))
  broker = await startBroker({ dir: join(root, "state"), idleMs: 0, policyPath: join(root, "policy.json") })
  const db = new Database(join(root, "state", "relay.db"))
  const now = Date.now()
  const insert = db.query(
    `INSERT INTO endpoints (id, handle, kind, harness, labels, created_at, last_seen, parent_ep, tree, depth) VALUES (?, ?, 'agent', 'claude-code', '{"role":"impl"}', ?, ?, NULL, NULL, 0)`,
  )
  db.transaction(() => {
    for (let i = 0; i < ROWS; i++) insert.run(`ep_seed${i}`, `seeded-${i}`, now - 3_600_000, now - 60_000)
  })()
  db.close()
})

afterAll(async () => {
  await broker.stop()
  rmSync(root, { recursive: true, force: true })
})

/** stdout of the CLI run with `args`, read through a socket in small pauses, as a harness that spawns it with piped stdio reads it */
function slowRead(args: string[]): Promise<{ text: string; code: number | null }> {
  const child = spawn(process.execPath, ["--no-env-file", entry, ...args], {
    stdio: ["ignore", "pipe", "ignore"],
    env: { ...process.env, SCP_DIR: join(root, "state") },
  })
  const chunks: Buffer[] = []
  child.stdout.on("data", (chunk: Buffer) => {
    chunks.push(chunk)
    child.stdout.pause()
    setTimeout(() => child.stdout.resume(), 2)
  })
  return new Promise((resolve) => child.on("close", (code) => resolve({ text: Buffer.concat(chunks).toString(), code })))
}

test("list --all --json of thousands of endpoints reaches a slow reader whole", async () => {
  const { text, code } = await slowRead(["list", "--all", "--json", "--human"])
  expect(code).toBe(0)
  const { endpoints } = JSON.parse(text) as { endpoints: { address: string }[] }
  expect(endpoints.filter((e) => e.address.startsWith("local/seeded-"))).toHaveLength(ROWS)
})

test("status --json and the plain list reach a slow reader whole", async () => {
  const status = await slowRead(["status", "--json", "--human"])
  expect(status.code).toBe(0)
  expect((JSON.parse(status.text) as { endpoints: unknown[] }).endpoints.length).toBeGreaterThanOrEqual(ROWS)
  const plain = await slowRead(["list", "--all", "--human"])
  expect(plain.text.split("\n").filter((line) => line.includes("local/seeded-"))).toHaveLength(ROWS)
})

/** the CLI as a shell command line, under Bun and, when it is installed, under Node from the build */
function runtimes(): [string, string][] {
  const quote = (word: string) => `'${word.replaceAll("'", "'\\''")}'`
  const bun = [process.execPath, "--no-env-file", entry].map(quote).join(" ")
  if (!node) return [["bun", bun]]
  ensureBuilt()
  return [
    ["bun", bun],
    ["node", [node, join(import.meta.dir, "..", "dist", "cli.js")].map(quote).join(" ")],
  ]
}

/** the exit code of the pipeline's first command, and what was left on stderr */
async function piped(pipeline: string): Promise<{ code: number; stderr: string }> {
  const status = join(root, `status-${crypto.randomUUID()}`)
  const child = Bun.spawn(["bash", "-c", `${pipeline}; echo "\${PIPESTATUS[0]}" > '${status}'`], {
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
    env: { ...process.env, SCP_DIR: join(root, "state") },
  })
  const stderr = await new Response(child.stderr).text()
  await child.exited
  return { code: Number(readFileSync(status, "utf8").trim()), stderr }
}

test("a reader that stops after the first line ends the command quietly", async () => {
  for (const [runtime, cli] of runtimes()) {
    for (const args of ["list --all", "list --all --json --human", "status --json"]) {
      const run = await piped(`${cli} ${args} | head -1 >/dev/null`)
      expect({ runtime, args, ...run }).toEqual({ runtime, args, code: 0, stderr: "" })
    }
  }
})

test("an error keeps its exit code when the reader of stderr is gone", async () => {
  for (const [runtime, cli] of runtimes()) {
    const run = await piped(`${cli} send 2>&1 >/dev/null | (exec 0<&-; true)`)
    expect({ runtime, code: run.code }).toEqual({ runtime, code: 125 })
  }
})
