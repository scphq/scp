import { afterAll, describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { join } from "node:path"
import { swarmBinary } from "./test-setup"

const entry = join(import.meta.dir, "cli.ts")
const root = mkdtempSync(join(process.env.HOME!, "notify-telegram-"))
afterAll(() => rmSync(root, { recursive: true, force: true }))

const TOKEN = "123456:SECRETsecret_-9"
const EVENT = {
  scp: 1,
  event: "decision",
  id: "msg_1",
  from: "local/worker",
  title: "Ship it?",
  body: "Ship it?",
  options: [{ id: "yes", label: "Ship" }],
  created_at: "2026-12-13T10:00:00.000Z",
  age_s: 400,
  machine: "mini",
}

/** `swarm notify-telegram` through the router, on the native swarm or on this CLI */
async function notify(native: boolean, url: string) {
  const env: Record<string, string> = {
    HOME: root,
    PATH: "/usr/bin:/bin",
    SCP_DIR: join(root, "relay"),
    SCP_HARNESS_DETECT: "0",
    SCP_TELEGRAM_API_URL: url,
    SCP_TELEGRAM_BOT_TOKEN: TOKEN,
    SCP_TELEGRAM_CHAT_ID: "42",
    ...(native
      ? { SCP_NATIVE: "1", SCP_SWARM_BIN: swarmBinary!, ...(process.env.SCP_ROUTE_LOG ? { SCP_ROUTE_LOG: process.env.SCP_ROUTE_LOG } : {}) }
      : { SCP_NATIVE: "0" }),
  }
  const child = Bun.spawn([process.execPath, "--no-env-file", entry, "notify-telegram"], {
    env,
    stdin: new TextEncoder().encode(`${JSON.stringify(EVENT)}\n`),
    stdout: "pipe",
    stderr: "pipe",
  })
  const [stdout, stderr, code] = await Promise.all([new Response(child.stdout).text(), new Response(child.stderr).text(), child.exited])
  return { code, stdout, stderr }
}

describe.skipIf(!swarmBinary)("notify-telegram on the native swarm", () => {
  test("the router hands it over, and it posts the decision to sendMessage", async () => {
    const got: { path: string; body: unknown }[] = []
    const server = Bun.serve({
      hostname: "127.0.0.1",
      port: 0,
      async fetch(request) {
        got.push({ path: new URL(request.url).pathname, body: await request.json() })
        return Response.json({ ok: true })
      },
    })
    try {
      expect(await notify(true, `http://127.0.0.1:${server.port}`)).toEqual({ code: 0, stdout: "", stderr: "" })
      expect(got).toHaveLength(1)
      expect(got[0]!.path).toBe(`/bot${TOKEN}/sendMessage`)
      expect(got[0]!.body).toMatchObject({ chat_id: "42" })
    } finally {
      server.stop(true)
    }
  })
})

test("the TypeScript CLI says notify-telegram runs only on the native swarm", async () => {
  const run = await notify(false, "http://127.0.0.1:9")
  expect(run.code).not.toBe(0)
  expect(run.stderr).toContain("swarm notify-telegram runs only on the native swarm")
  expect(run.stderr).not.toContain("SECRET")
})
