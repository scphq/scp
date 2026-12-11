import { afterEach, beforeAll, expect, test } from "bun:test"
import { mkdtempSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { RelayError } from "@scp-dev/core"
import { build } from "../../../apps/objectives/scripts/build"
import { createLocalDashboard } from "./objectives-local"

const appDir = new URL(`file://${mkdtempSync(join(tmpdir(), "obj-local-app-"))}/`)
beforeAll(async () => {
  await build({ out: appDir })
})

const closers: (() => Promise<void>)[] = []
afterEach(async () => {
  for (const c of closers.splice(0)) await c()
})

async function start(limits?: Record<string, unknown>) {
  const calls: { method: string; params: unknown }[] = []
  const link = {
    async request<T>(method: string, params: object = {}): Promise<T> {
      calls.push({ method, params })
      if (method === "obj_spaces") return { spaces: [{ id: "spc_1", address: "local/scp" }] } as T
      if (method === "obj_records" && "cursor" in params) return { records: [{ id: "viw_2" }], cursor: null } as T
      if (method === "obj_records") return { records: [{ id: "viw_1" }], cursor: "next" } as T
      if (method === "obj_inbox") return { unread: 3, notifications: [] } as T
      if (method === "obj_ask") throw new RelayError("not_found", "No such item.")
      return { echoed: method, params } as T
    },
    close() {},
  }
  const d = createLocalDashboard({
    link,
    me: { id: "ep_human", address: "local/laptop/me", name: "You" },
    capabilities: ["objectives", "objectives.chat", "local_addresses"],
    limits,
    appDir,
  })
  const port = await d.listen("127.0.0.1", 0)
  closers.push(() => d.close())
  const base = `http://127.0.0.1:${port}`
  const launchUrl = d.launchUrl("127.0.0.1")
  const opened = await fetch(launchUrl, { redirect: "manual" })
  expect(opened.status).toBe(302)
  const cookie = opened.headers.getSetCookie()[0]!.split(";")[0]!
  const token = ((await (await fetch(`${base}/objectives/config.json`, { headers: { cookie } })).json()) as { token: string }).token
  const auth = { authorization: `Bearer ${token}`, cookie }
  return { base, port, token, auth, calls, cookie, launchUrl }
}

test("serves the app with its config route, and the API only with the run's secret", async () => {
  const { base, auth } = await start()
  const page = await fetch(`${base}/objectives/decisions`, { headers: { cookie: auth.cookie } })
  expect(page.status).toBe(200)
  const html = await page.text()
  expect(html).toContain('data-config="/objectives/config.json"')
  expect(html).toContain('data-base="/objectives"')
  expect(page.headers.get("content-security-policy")).toContain("connect-src 'self'")
  expect((await fetch(`${base}/v1/obj/bootstrap`, { headers: { cookie: auth.cookie } })).status).toBe(401)
  const boot = (await (await fetch(`${base}/v1/obj/bootstrap`, { headers: auth })).json()) as Record<string, unknown>
  expect(boot.me).toEqual({ id: "ep_human", kind: "human", address: "local/laptop/me", name: "You" })
  expect(boot.capabilities).toEqual(["objectives.chat"])
  expect(boot.unread).toBe(3)
  expect(boot.views).toEqual([{ id: "viw_1" }, { id: "viw_2" }])
})

test("bootstrap reports the broker's limits, so the app pages and batches within them", async () => {
  const { base, auth } = await start({ objPageMax: 50, objBatchOps: 20 })
  const boot = (await (await fetch(`${base}/v1/obj/bootstrap`, { headers: auth })).json()) as { limits: Record<string, unknown> }
  expect(boot.limits).toMatchObject({ objPageMax: 50, objBatchOps: 20 })
})

test("rpc forwards obj_* calls to the broker, one by one, and keeps internals out", async () => {
  const { base, auth, calls } = await start()
  const post = (body: unknown) =>
    fetch(`${base}/v1/obj/rpc`, { method: "POST", headers: { ...auth, "content-type": "application/json" }, body: JSON.stringify(body) })
  const one = (await (await post({ jsonrpc: "2.0", id: 7, method: "obj_items", params: { limit: 5 } })).json()) as { id: number; result: unknown }
  expect(one).toEqual({ jsonrpc: "2.0", id: 7, result: { echoed: "obj_items", params: { limit: 5 } } } as never)
  const batch = (await (
    await post([
      { jsonrpc: "2.0", id: 1, method: "obj_watch", params: {} },
      { jsonrpc: "2.0", id: 2, method: "send", params: {} },
      { jsonrpc: "2.0", id: 3, method: "obj_ask", params: { item: "x" } },
    ])
  ).json()) as { id: number; error?: { code: number; data: { error: string } } }[]
  expect(batch.map((r) => r.error?.code)).toEqual([-32601, -32601, -32004])
  expect(batch[2]!.error!.data.error).toBe("not_found")
  expect(calls.some((c) => c.method === "obj_watch" || c.method === "send")).toBe(false)
  const tooMany = await post(Array.from({ length: 21 }, (_, i) => ({ jsonrpc: "2.0", id: i, method: "obj_items" })))
  expect(tooMany.status).toBe(400)
})

test("a foreign Host or a cross-site config read is refused", async () => {
  const { port, base } = await start()
  const { request } = await import("node:http")
  const status = await new Promise<number>((resolve) => {
    const r = request({ host: "127.0.0.1", port, path: "/objectives/config.json", headers: { host: "evil.example" } }, (res) => {
      res.resume()
      resolve(res.statusCode ?? 0)
    })
    r.end()
  })
  expect(status).toBe(421)
  expect((await fetch(`${base}/objectives/config.json`, { headers: { "sec-fetch-site": "cross-site" } })).status).toBe(401)
})

test("only the browser that opened the printed address gets in, and the address works once", async () => {
  const { base, token, launchUrl, cookie } = await start()
  expect((await fetch(`${base}/objectives/config.json`)).status).toBe(401)
  expect((await fetch(`${base}/objectives/`)).status).toBe(401)
  expect((await fetch(`${base}/v1/obj/bootstrap`, { headers: { authorization: `Bearer ${token}` } })).status).toBe(401)
  expect((await fetch(launchUrl, { redirect: "manual" })).status).toBe(403)
  expect((await fetch(`${base}/objectives/config.json`, { headers: { cookie, "sec-fetch-site": "cross-site" } })).status).toBe(403)
})
