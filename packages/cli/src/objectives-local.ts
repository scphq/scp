import { randomBytes, timingSafeEqual } from "node:crypto"
import { readFile } from "node:fs/promises"
import { createServer, type IncomingMessage, type ServerResponse } from "node:http"
import { APP_FILE, shell } from "../../../apps/objectives/scripts/shell"

/** the part of a broker connection the local dashboard needs */
export interface BrokerLink {
  request<T = unknown>(method: string, params?: object): Promise<T>
  close(): void
}

export interface LocalOptions {
  /** a broker connection already said hello as the human at a terminal */
  link: BrokerLink
  /** the hello result: the human's endpoint and the broker's capabilities */
  me: { id: string; address: string | null; name: string }
  capabilities: string[]
  /** the limits the broker's hello reported, which the app pages and batches within */
  limits?: Record<string, unknown> | undefined
  /** the folder that holds the built app: its content-hashed files and manifest.json */
  appDir: URL
}

const RPC_BODY_MAX = 2 * 1024 * 1024
/** wire methods the browser may not call: bridge and stream internals */
const REFUSED = new Set(["obj_forward", "obj_watch", "obj_chat_state"])
const CODES: Record<string, number> = { method_not_found: -32601, invalid_params: -32602, not_found: -32004 }
const CSP =
  "default-src 'none'; style-src 'self' https://fonts.googleapis.com; font-src https://fonts.gstatic.com; script-src 'self'; connect-src 'self'; img-src 'self' data:; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"

interface RpcCall {
  jsonrpc?: string
  id?: unknown
  method?: unknown
  params?: unknown
}

/**
 * the objectives app on this machine's broker, for local spaces: a loopback server that serves the
 * app and answers SPEC 1.2's HTTP routes by calling the broker's `obj_*` methods as the human.
 * Only the browser that opens the one-time address printed at the terminal gets in: it trades that
 * code for an HttpOnly session cookie, which every page, the config route and the API need. The API
 * also needs a per-run bearer secret the app reads from the config route, which other sites cannot
 * read, and the Host header must be the loopback one, against DNS rebinding.
 */
export function createLocalDashboard(o: LocalOptions) {
  const secret = randomBytes(32).toString("base64url")
  /** the one-time code in the address printed at the terminal; it trades for the browser's session cookie */
  let launch: string | null = randomBytes(24).toString("base64url")
  const session = randomBytes(32).toString("base64url")
  let port = 0
  const hostOK = (req: IncomingMessage): boolean => {
    const host = req.headers.host ?? ""
    return host === `127.0.0.1:${port}` || host === `localhost:${port}` || host === `[::1]:${port}`
  }
  const same = (a: string, b: string): boolean => {
    const x = Buffer.from(a)
    const y = Buffer.from(b)
    return x.length === y.length && timingSafeEqual(x, y)
  }
  /** the browser that opened the printed address: other local users and other sites never get this cookie */
  const launched = (req: IncomingMessage): boolean => {
    const cookie = (req.headers.cookie ?? "").split(";").map((c) => c.trim().split("=")) as [string, string?][]
    const value = cookie.find(([k]) => k === "scp_local")?.[1] ?? ""
    return same(value, session)
  }
  const authed = (req: IncomingMessage): boolean => launched(req) && same(req.headers.authorization ?? "", `Bearer ${secret}`)
  const send = (res: ServerResponse, status: number, body: unknown, type = "application/json; charset=utf-8", extra: Record<string, string> = {}): void => {
    res.writeHead(status, { "content-type": type, "cache-control": "no-store", "x-content-type-options": "nosniff", ...extra })
    res.end(typeof body === "string" || Buffer.isBuffer(body) ? body : JSON.stringify(body))
  }
  const call = async (c: RpcCall) => {
    const id = c.id ?? null
    if (typeof c.method !== "string" || !c.method.startsWith("obj_") || REFUSED.has(c.method))
      return {
        jsonrpc: "2.0",
        id,
        error: { code: -32601, message: "Not an objectives method this page may call.", data: { code: "method_not_found", error: "method_not_found" } },
      }
    const params = c.params && typeof c.params === "object" && !Array.isArray(c.params) ? c.params : {}
    try {
      return { jsonrpc: "2.0", id, result: await o.link.request(c.method, params) }
    } catch (e) {
      const code = (e as { code?: string }).code ?? "internal"
      const detail = (e as { detail?: Record<string, unknown> }).detail ?? {}
      return {
        jsonrpc: "2.0",
        id,
        error: { code: CODES[code] ?? -32000, message: e instanceof Error ? e.message : "The broker refused the call.", data: { ...detail, error: code } },
      }
    }
  }
  const views = async (): Promise<unknown[]> => {
    const out: unknown[] = []
    let cursor: string | null = null
    do {
      const page: { records: unknown[]; cursor?: string | null } = await o.link.request("obj_records", {
        type: "view",
        space: null,
        ...(cursor ? { cursor } : {}),
      })
      out.push(...page.records)
      cursor = page.cursor ?? null
    } while (cursor)
    return out
  }
  const bootstrap = async () => {
    const [spaces, saved, inbox] = await Promise.all([
      o.link.request<{ spaces: unknown[] }>("obj_spaces", {}),
      views().catch(() => []),
      o.link.request<{ unread: number }>("obj_inbox", { unread: true, limit: 1 }),
    ])
    return {
      capabilities: o.capabilities.filter((c) => c.startsWith("objectives.")),
      me: { id: o.me.id, kind: "human", address: o.me.address, name: o.me.name },
      member: { id: o.me.id, name: o.me.name, role: "owner" },
      spaces: spaces.spaces,
      views: saved,
      unread: inbox.unread,
      limits: o.limits ?? {},
    }
  }
  const server = createServer(async (req, res) => {
    try {
      if (!hostOK(req)) return send(res, 421, { error: "misdirected" })
      const url = new URL(req.url ?? "/", "http://local.invalid")
      const path = url.pathname
      const get = req.method === "GET" || req.method === "HEAD"
      if (get && path === "/objectives/launch") {
        const code = url.searchParams.get("code") ?? ""
        if (!launch || !same(code, launch))
          return send(res, 403, "This address was used already. Run swarm dashboard again for a new one.", "text/plain; charset=utf-8")
        launch = null
        return send(res, 302, "", "text/plain", { location: "/objectives/", "set-cookie": `scp_local=${session}; HttpOnly; SameSite=Strict; Path=/` })
      }
      if (!launched(req)) return send(res, 401, "Open the address swarm dashboard printed in your terminal.", "text/plain; charset=utf-8")
      if (get && path === "/") return send(res, 302, "", "text/plain", { location: "/objectives/" })
      if (get && path === "/objectives/config.json") {
        if (req.headers["sec-fetch-site"] && req.headers["sec-fetch-site"] !== "same-origin") return send(res, 403, { error: "bad_origin" })
        return send(res, 200, { token: secret })
      }
      const name = path.startsWith("/objectives/") ? path.slice("/objectives/".length) : ""
      if (get && APP_FILE.test(name)) {
        const data = await readFile(new URL(name, o.appDir))
        return send(res, 200, data, name.endsWith(".css") ? "text/css; charset=utf-8" : "text/javascript; charset=utf-8", {
          "cache-control": "public, max-age=31536000, immutable",
        })
      }
      if (get && (path === "/objectives" || path.startsWith("/objectives/"))) {
        const files = JSON.parse(await readFile(new URL("manifest.json", o.appDir), "utf8")) as { js: string; css: string }
        const html = shell({ files, assets: "/objectives", base: "/objectives", config: "/objectives/config.json" })
        return send(res, 200, html, "text/html; charset=utf-8", {
          "content-security-policy": CSP,
          "referrer-policy": "same-origin",
          "x-frame-options": "DENY",
        })
      }
      if (path === "/v1/obj/bootstrap" && get) {
        if (!authed(req)) return send(res, 401, { error: "unauthorized" })
        return send(res, 200, await bootstrap())
      }
      if (path === "/v1/obj/rpc" && req.method === "POST") {
        if (!authed(req)) return send(res, 401, { error: "unauthorized" })
        if (req.headers["content-type"]?.split(";")[0]?.trim().toLowerCase() !== "application/json") return send(res, 415, { error: "bad_content_type" })
        const chunks: Buffer[] = []
        let size = 0
        for await (const chunk of req) {
          size += chunk.length
          if (size > RPC_BODY_MAX) return send(res, 413, { error: "body_too_large" })
          chunks.push(Buffer.from(chunk))
        }
        let body: unknown
        try {
          body = JSON.parse(Buffer.concat(chunks).toString())
        } catch {
          return send(res, 400, { error: "bad_json" })
        }
        if (Array.isArray(body)) {
          if (body.length > 20) return send(res, 400, { error: "batch_too_large" })
          const out = []
          for (const c of body) out.push(await call(c as RpcCall))
          return send(res, 200, out)
        }
        if (!body || typeof body !== "object") return send(res, 400, { error: "bad_json" })
        return send(res, 200, await call(body as RpcCall))
      }
      send(res, 404, { error: "not_found" })
    } catch {
      if (!res.headersSent) send(res, 502, { error: "broker_unavailable" })
      else res.end()
    }
  })
  return {
    server,
    listen(host: string, at: number): Promise<number> {
      return new Promise((resolve) => {
        server.listen(at, host, () => {
          const a = server.address()
          port = typeof a === "object" && a ? a.port : at
          resolve(port)
        })
      })
    },
    /** the address to open, once: it carries the launch code */
    launchUrl(host: string): string {
      return `http://${host.includes(":") ? `[${host}]` : host}:${port}/objectives/launch?code=${launch ?? ""}`
    },
    close(): Promise<void> {
      o.link.close()
      return new Promise((resolve) => server.close(() => resolve()))
    },
  }
}
