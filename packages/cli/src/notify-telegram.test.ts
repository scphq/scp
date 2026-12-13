import { afterAll, describe, expect, test } from "bun:test"
import { Database } from "bun:sqlite"
import { chmodSync, existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { join } from "node:path"
import { daemonEnv } from "./common"
import { nativeDaemonEnv } from "./native"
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

type Got = { path: string; body: { chat_id?: string; text?: string } }

/** a Bot API stand-in on loopback that accepts every message */
function fakeTelegram() {
  const got: Got[] = []
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      got.push({ path: new URL(request.url).pathname, body: (await request.json()) as Got["body"] })
      return Response.json({ ok: true, result: {} })
    },
  })
  return { got, url: `http://127.0.0.1:${server.port}`, stop: () => server.stop(true) }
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

async function until(done: () => boolean, ms: number): Promise<boolean> {
  const end = Date.now() + ms
  while (Date.now() < end) {
    if (done()) return true
    await Bun.sleep(50)
  }
  return done()
}

describe.skipIf(!swarmBinary)("notify-telegram on the native swarm", () => {
  test("the router hands it over, and it posts the decision to sendMessage", async () => {
    const telegram = fakeTelegram()
    try {
      expect(await notify(true, telegram.url)).toEqual({ code: 0, stdout: "", stderr: "" })
      expect(telegram.got).toHaveLength(1)
      expect(telegram.got[0]!.path).toBe(`/bot${TOKEN}/sendMessage`)
      expect(telegram.got[0]!.body).toMatchObject({ chat_id: "42" })
    } finally {
      telegram.stop()
    }
  })

  test("the documented swarm notify-telegram runs from the environment a CLI-started broker has", async () => {
    const telegram = fakeTelegram()
    // short enough that the broker's socket stays inside its relay directory
    const base = mkdtempSync("/tmp/scp-notify-")
    const dir = join(base, "relay")
    const home = join(base, "home")
    const bin = join(base, "bin")
    const policy = join(base, "config", "policy.json")
    for (const path of [dir, bin, join(home, ".config", "scp"), join(base, "config")]) mkdirSync(path, { recursive: true, mode: 0o700 })
    // `swarm` on the broker's PATH is this CLI's router; the stand-in API URL is all the shim adds
    writeFileSync(
      join(bin, "swarm"),
      `#!/bin/sh\nSCP_TELEGRAM_API_URL=${telegram.url} exec ${JSON.stringify(process.execPath)} --no-env-file ${JSON.stringify(entry)} "$@"\n`,
    )
    chmodSync(join(bin, "swarm"), 0o755)
    writeFileSync(join(home, ".config", "scp", "telegram.json"), JSON.stringify({ bot_token: TOKEN, chat_id: "42" }), { mode: 0o600 })
    writeFileSync(join(base, "config", "notifiers.json"), JSON.stringify({ telegram: { command: ["swarm", "notify-telegram"] } }))
    const env = nativeDaemonEnv(
      daemonEnv(dir, { PATH: `${bin}:/usr/bin:/bin`, HOME: home, SCP_NATIVE: "1", SCP_SWARM_BIN: swarmBinary!, SCP_TELEGRAM_API_URL: "http://127.0.0.1:9" }),
    )
    const broker = async (work: () => Promise<void>) => {
      const child = Bun.spawn([swarmBinary!, "daemon", "--policy", policy], { env, cwd: dir, stdout: "ignore", stderr: "ignore" })
      try {
        expect(await until(() => existsSync(join(dir, "relay.sock")), 10_000)).toBe(true)
        await work()
      } finally {
        child.kill("SIGTERM")
        await child.exited
      }
    }
    try {
      await broker(async () => {})
      const now = Date.now()
      const db = new Database(join(dir, "relay.db"))
      db.run("INSERT INTO endpoints (id, handle, kind, created_at) VALUES ('ep_asker', 'asker', 'agent', ?)", [now])
      db.run(
        "INSERT INTO messages (id, thread, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, decision) VALUES ('msg_asked', 'thr_asked', 'request', 'ep_asker', 'local/', 'Ship it?', 'text/plain', 'public', '[]', 0, ?, ?, ?)",
        [now - 600_000, now + 86_400_000, JSON.stringify({ type: "choice", title: "Ship it?", options: [{ id: "yes", label: "Ship" }] })],
      )
      db.close()
      // a broker runs its notifiers as it starts, then every minute
      await broker(async () => {
        expect(await until(() => telegram.got.length > 0, 20_000)).toBe(true)
      })
      expect(telegram.got).toHaveLength(1)
      expect(telegram.got[0]!.path).toBe(`/bot${TOKEN}/sendMessage`)
      expect(telegram.got[0]!.body.chat_id).toBe("42")
      expect(telegram.got[0]!.body.text).toContain("From: local/asker\n\nShip it?\n\nOptions:\n- [yes] Ship")
      const audit = new Database(join(dir, "relay.db"))
      const rows = audit.query("SELECT detail FROM audit WHERE event = 'notify'").all() as { detail: string }[]
      audit.close()
      expect(rows.map((row) => JSON.parse(row.detail))).toMatchObject([{ notifier: "telegram", decision: "msg_asked", ok: true, code: 0 }])
    } finally {
      telegram.stop()
      rmSync(base, { recursive: true, force: true })
    }
  }, 60_000)
})

test("the TypeScript CLI says notify-telegram runs only on the native swarm", async () => {
  const run = await notify(false, "http://127.0.0.1:9")
  expect(run.code).not.toBe(0)
  expect(run.stderr).toContain("swarm notify-telegram runs only on the native swarm")
  expect(run.stderr).not.toContain("SECRET")
})
