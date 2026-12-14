import { afterAll, describe, expect, test } from "bun:test"
import { Database } from "bun:sqlite"
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { hostname } from "node:os"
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

const TRAILER = "\n\nAnswer it at the computer; a reply here does not reach it."

/** " on <this host's short name>", or nothing for a host without one, as the native swarm names the machine */
function onThisHost(): string {
  const host = hostname().split(".")[0]
  return host ? ` on ${host}` : ""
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
  test("the router hands it over, and it posts no agent text to sendMessage by default", async () => {
    const telegram = fakeTelegram()
    try {
      expect(await notify(true, telegram.url)).toEqual({ code: 0, stdout: "", stderr: "" })
      expect(telegram.got).toHaveLength(1)
      expect(telegram.got[0]!.path).toBe(`/bot${TOKEN}/sendMessage`)
      expect(telegram.got[0]!.body).toMatchObject({ chat_id: "42", text: `A decision has waited 6 min${onThisHost()}${TRAILER}` })
    } finally {
      telegram.stop()
    }
  })

  test("the built-in telegram notifier runs from the environment a CLI-started broker has", async () => {
    const telegram = fakeTelegram()
    // short enough that the broker's socket stays inside its relay directory
    const base = mkdtempSync("/tmp/scp-notify-")
    const dir = join(base, "relay")
    const home = join(base, "home")
    const policy = join(base, "config", "policy.json")
    for (const path of [dir, join(home, ".config", "scp"), join(base, "config")]) mkdirSync(path, { recursive: true, mode: 0o700 })
    // the stand-in credentials come with the stand-in API URL, in the only place the built-in reads either
    writeFileSync(join(home, ".config", "scp", "telegram.json"), JSON.stringify({ bot_token: TOKEN, chat_id: "42", api_url: telegram.url }), {
      mode: 0o600,
    })
    writeFileSync(join(base, "config", "notifiers.json"), JSON.stringify({ telegram: {} }))
    const env = nativeDaemonEnv(daemonEnv(dir, { PATH: "/usr/bin:/bin", HOME: home, SCP_NATIVE: "1", SCP_SWARM_BIN: swarmBinary! }))
    const db = join(dir, "relay.db")
    const notified = () => {
      if (!existsSync(db)) return [] as { detail: string; done: number }[]
      const read = new Database(db, { readonly: true })
      try {
        return read
          .query(
            "SELECT a.detail AS detail, (SELECT COUNT(*) FROM decision_notices WHERE notified_at IS NOT NULL) AS done FROM audit a WHERE a.event = 'notify'",
          )
          .all() as { detail: string; done: number }[]
      } finally {
        read.close()
      }
    }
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
      const write = new Database(db)
      write.run("INSERT INTO endpoints (id, handle, kind, created_at) VALUES ('ep_asker', 'asker', 'agent', ?)", [now])
      write.run(
        "INSERT INTO messages (id, thread, kind, from_ep, to_addr, body, mime, data_class, attachments, hop, created_at, expires_at, decision) VALUES ('msg_asked', 'thr_asked', 'request', 'ep_asker', 'local/', 'Ship it?', 'text/plain', 'public', '[]', 0, ?, ?, ?)",
        [now - 600_000, now + 86_400_000, JSON.stringify({ type: "choice", title: "Ship it?", options: [{ id: "yes", label: "Ship" }] })],
      )
      write.close()
      // a broker runs its notifiers as it starts, then every minute; it stops once the notice and its audit are committed
      await broker(async () => {
        expect(await until(() => notified().some((row) => row.done === 1), 20_000)).toBe(true)
      })
      expect(telegram.got).toHaveLength(1)
      expect(telegram.got[0]!.path).toBe(`/bot${TOKEN}/sendMessage`)
      expect(telegram.got[0]!.body.chat_id).toBe("42")
      expect(telegram.got[0]!.body.text).toBe(`A decision has waited 10 min${onThisHost()}${TRAILER}`)
      expect(notified().map((row) => JSON.parse(row.detail))).toMatchObject([{ notifier: "telegram", decision: "msg_asked", ok: true, code: 0 }])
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
