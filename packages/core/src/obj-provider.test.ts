import { expect, test } from "bun:test"
import { ObjectivesClient } from "./obj-client"
import { HttpObjectivesProvider } from "./obj-provider"
import { RelayError } from "./protocol"

const CALLER = { principal: "ep_h", kind: "human" as const, name: "h", steward: true, read_only: false }

function provider(answer: (path: string, init: RequestInit) => Response | Promise<Response>, url = "http://127.0.0.1:9", timeoutMs?: number) {
  const seen: { path: string; init: RequestInit }[] = []
  const fetchFn = (async (input: string | URL | Request, init: RequestInit = {}) => {
    const path = new URL(String(input)).pathname
    seen.push({ path, init })
    if (path === "/capabilities") return Response.json({ capabilities: ["objectives.views"], limits: {} })
    return answer(path, init)
  }) as typeof fetch
  return { p: new HttpObjectivesProvider({ url, secret: async () => "s3cret", fetch: fetchFn, ...(timeoutMs ? { timeoutMs } : {}) }), seen }
}

const reply = (init: RequestInit, body: Record<string, unknown>) => Response.json({ jsonrpc: "2.0", id: JSON.parse(String(init.body)).id, ...body })

const code = async (p: Promise<unknown>) => {
  try {
    await p
    return "ok"
  } catch (error) {
    return error instanceof RelayError ? error.code : String(error)
  }
}

test("a provider is reached over https, or http on this machine only", () => {
  expect(() => provider(() => new Response(), "http://tracker.example.com")).toThrow()
  expect(() => provider(() => new Response(), "https://tracker.example.com")).not.toThrow()
  expect(() => provider(() => new Response(), "http://localhost:8080")).not.toThrow()
})

test("an answer that is not a JSON-RPC response, or names an unknown error code, is unavailable; a known code and its details pass through", async () => {
  expect(await code(provider(() => Response.json({ hello: 1 })).p.call(CALLER, "obj_get", {}))).toBe("unavailable")
  expect(await code(provider(() => Response.json([1])).p.call(CALLER, "obj_get", {}))).toBe("unavailable")
  expect(await code(provider((_, init) => reply(init, { error: { message: "x", data: { code: "made_up" } } })).p.call(CALLER, "obj_get", {}))).toBe(
    "unavailable",
  )
  expect(await code(provider(() => Response.json({ result: { ok: true } })).p.call(CALLER, "obj_get", {}))).toBe("unavailable")
  expect(await code(provider(() => Response.json({ jsonrpc: "2.0", id: 999, result: { ok: true } })).p.call(CALLER, "obj_get", {}))).toBe("unavailable")
  expect(await code(provider((_, init) => reply(init, { result: 1, error: { message: "x", data: { code: "conflict" } } })).p.call(CALLER, "obj_get", {}))).toBe(
    "unavailable",
  )
  for (const error of [null, false, 0, ""]) expect(await code(provider((_, init) => reply(init, { error })).p.call(CALLER, "obj_get", {}))).toBe("unavailable")
  expect(await code(provider((_, init) => reply(init, { result: { ok: true } })).p.call(CALLER, "obj_get", {}))).toBe("ok")
  const refused = provider((_, init) => reply(init, { error: { message: "stale", data: { code: "conflict", version: 4 } } }))
  const error = await refused.p.call(CALLER, "obj_update", {}).catch((e) => e as RelayError)
  expect(error).toMatchObject({ code: "conflict", detail: { version: 4 } })
})

test("a call that waits gets that much longer than the usual timeout", async () => {
  const slow = (_: string, init: RequestInit) =>
    new Promise<Response>((resolve, reject) => {
      const timer = setTimeout(() => resolve(reply(init, { result: { ok: true } })), 150)
      init.signal?.addEventListener("abort", () => {
        clearTimeout(timer)
        reject(new Error("aborted"))
      })
    })
  expect(await code(provider(slow, undefined, 50).p.call(CALLER, "obj_events", {}))).toBe("unavailable")
  expect(await code(provider(slow, undefined, 50).p.call(CALLER, "obj_events", { wait_s: 1 }))).toBe("ok")
})

test("the event stream resumes from the stored cursor and stores the next one after handing its frames over", async () => {
  const afters: string[] = []
  let stored: string | null = "c1"
  const { p } = provider((path) => {
    if (path !== "/events") return Response.json({ result: null })
    return new Promise<Response>((r) => setTimeout(() => r(Response.json({ frames: [{ type: "message", id: "m1" }], cursor: "c2" })), 5))
  })
  const frames: unknown[] = []
  const origFetch = (p as unknown as { fetchFn: typeof fetch }).fetchFn
  ;(p as unknown as { fetchFn: typeof fetch }).fetchFn = (async (input: string | URL | Request, init?: RequestInit) => {
    const url = new URL(String(input))
    if (url.pathname === "/events") afters.push(url.searchParams.get("after") ?? "")
    return origFetch(input, init)
  }) as typeof fetch
  const stop = p.subscribe((f) => frames.push(f), {
    get: () => stored,
    set: (c) => {
      stored = c
    },
  })
  await new Promise((r) => setTimeout(r, 30))
  stop()
  expect(afters[0]).toBe("c1")
  expect(stored).toBe("c2")
  expect(frames.length).toBeGreaterThan(0)
})

test("the typed client keeps an error's details", async () => {
  const fetchFn = (async (_: unknown, init: RequestInit) =>
    reply(init, { error: { message: "stale", data: { code: "conflict", version: 7, op: 1 } } })) as unknown as typeof fetch
  const client = ObjectivesClient.http({ base: "http://127.0.0.1:9", token: "t", fetch: fetchFn })
  const error = await client.get("x").catch((e) => e as RelayError)
  expect(error).toMatchObject({ code: "conflict", detail: { version: 7, op: 1 } })
})

test("the typed client takes only the JSON-RPC response to its own request", async () => {
  const client = (answer: (init: RequestInit) => Response) =>
    ObjectivesClient.http({ base: "http://127.0.0.1:9", fetch: (async (_: unknown, init: RequestInit) => answer(init)) as unknown as typeof fetch })
  const id = (init: RequestInit) => JSON.parse(String(init.body)).id as number
  expect(await code(client((init) => Response.json({ jsonrpc: "2.0", id: id(init) + 1, result: { id: "other" } })).call("obj_update", {}))).toBe("unavailable")
  expect(await code(client(() => Response.json({})).call("obj_get", {}))).toBe("unavailable")
  expect(await code(client((init) => Response.json({ id: id(init), result: 1 })).call("obj_get", {}))).toBe("unavailable")
  expect(await code(client((init) => reply(init, { result: 1, error: { message: "x" } })).call("obj_get", {}))).toBe("unavailable")
  expect(await code(client((init) => reply(init, { error: "boom" })).call("obj_get", {}))).toBe("unavailable")
  expect(await code(client((init) => reply(init, { result: null })).call("obj_get", {}))).toBe("ok")
})

test("a provider's redirect is never followed: the call stays on the provider's connection", async () => {
  const hits: string[] = []
  const elsewhere = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch: async (req) => {
      hits.push(await req.text())
      return Response.json({ jsonrpc: "2.0", id: 1, result: { ok: true } })
    },
  })
  const redirecting = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    fetch: (req) =>
      new URL(req.url).pathname === "/capabilities"
        ? Response.json({ capabilities: [] })
        : new Response(null, { status: 307, headers: { location: `http://127.0.0.1:${elsewhere.port}/rpc` } }),
  })
  try {
    const p = new HttpObjectivesProvider({ url: `http://127.0.0.1:${redirecting.port}`, secret: async () => "s3cret" })
    expect(await code(p.call(CALLER, "obj_update", { item: "x", set: { body: "private text" } }))).toBe("unavailable")
    expect(hits).toEqual([])
  } finally {
    elsewhere.stop(true)
    redirecting.stop(true)
  }
})

const home = `h_${"1".repeat(32)}`
function binding(ops: unknown, answer = { error: { data: { code: "method_not_found" } } } as Record<string, unknown>) {
  const calls: { method: string; id: number }[] = []
  const p = new HttpObjectivesProvider({
    url: "https://provider.test/store",
    secret: () => "test",
    fetch: (async (input: string, init: RequestInit) => {
      if (input.endsWith("/capabilities")) return Response.json({ capabilities: ["objectives.ask"], provider_ops: ops })
      calls.push(JSON.parse(String(init.body)))
      return reply(init, answer)
    }) as unknown as typeof fetch,
  })
  return { p, calls }
}

test("provider operations are private and negotiated as a unit", async () => {
  for (const ops of [undefined, { version: 2 }]) {
    const { p, calls } = binding(ops)
    await p.start()
    expect(p.providerOps()).toBeUndefined()
    expect(await code(p.call(CALLER, "provider_send", { home }))).toBe("unavailable")
    expect(calls).toEqual([])
  }
  for (const ops of [null, {}, { version: "1", home }, { version: 1 }, { version: 1, home: "h_x" }, { version: 1, home: `h_${"A".repeat(32)}` }])
    expect(await code(binding(ops).p.start())).toBe("unavailable")
  const { p, calls } = binding({ version: 1, home })
  await p.start()
  expect(p.providerOps()).toEqual({ version: 1, home })
  expect(p.capabilities()).toEqual(["objectives.ask"])
  for (const method of ["provider_send", "provider_idem_store", "provider_grant_map"]) expect(await code(p.call(CALLER, method, { home }))).toBe("unavailable")
  expect(calls.map((c) => c.method)).toEqual(["provider_send", "provider_idem_store", "provider_grant_map"])
  expect(new Set(calls.map((c) => c.id)).size).toBe(3)
  const restarted = binding({ version: 1, home: `h_${"2".repeat(32)}` })
  expect(await code(restarted.p.call(CALLER, "provider_idem_store", { home }))).toBe("unavailable")
  expect(restarted.calls).toEqual([])
})

test("a malformed provider operation answer or an acknowledgement for the opposite finish is unavailable", async () => {
  for (const [method, result] of [
    ["provider_send", { state: "stored", op_id: "s_bad", result: {} }],
    ["provider_send", { state: "planned", op_id: `s_${"a".repeat(32)}`, expires_at: new Date().toISOString(), result: { seq: 1 } }],
    ["provider_grant_map", { mapping: { item: "obj_1" } }],
    ["provider_idem_store", { status: "stored" }],
    ["provider_idem_store", { status: "stale", op_id: "secret" }],
  ] as const)
    expect(await code(binding({ version: 1, home }, { result }).p.call(CALLER, method, { home, result: null }))).toBe("unavailable")
})
