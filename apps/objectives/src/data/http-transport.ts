import type { Call, CallResult, Transport } from "./transport";
import type { Bootstrap, ObjStreamEvent } from "./wire";

export interface HttpOptions {
  /** where the spec'd routes hang off: "" for same-origin, or another implementation's origin and prefix */
  base?: string;
  /** the WebSocket URL of the events stream; `obj=1` is added */
  events?: string;
  /** a bearer credential, sent as Authorization; with it, no cookies go */
  token?: string;
  /** a same-origin CSRF token, sent as `x-csrf-token` on every POST */
  csrf?: string;
  /** a route that answers `{csrf}`, read once before the first POST when no token was given */
  session?: string;
  /** the org handle, sent as `?org=` to a host that serves many */
  org?: string;
  /** where a signed-out browser goes; none means only an error */
  signIn?: string;
  fetch?: typeof fetch;
}

/** SPEC 1.2's HTTP binding (CONTRACT.md section 10), against any implementation */
export function httpTransport(o: HttpOptions = {}): Transport {
  const f = o.fetch ?? fetch.bind(globalThis);
  const base = (o.base ?? "").replace(/\/+$/, "");
  const org = o.org ? `?org=${encodeURIComponent(o.org)}` : "";
  /** with a bearer, cookies go only to this page's own origin (the local dashboard pairs both); never to another one */
  const credsFor = (url: string): RequestCredentials => {
    const cross = new URL(url, location.href).origin !== location.origin;
    if (o.token) return cross ? "omit" : "same-origin";
    return cross ? "include" : "same-origin";
  };
  const credentials = credsFor(`${base}/v1/obj/rpc`);
  const auth: Record<string, string> = o.token ? { authorization: `Bearer ${o.token}` } : {};
  let id = 0;
  let csrf: Promise<string | undefined> | null = o.csrf && !o.token ? Promise.resolve(o.csrf) : null;
  const token = (): Promise<string | undefined> => {
    if (o.token) return Promise.resolve(undefined);
    if (!csrf && o.session)
      csrf = f(o.session, { credentials: credsFor(o.session), cache: "no-store", headers: { accept: "application/json" } })
        .then((r) => r.json() as Promise<{ csrf?: string }>)
        .then((d) => d.csrf)
        .catch(() => undefined)
        .then((t) => {
          if (!t) csrf = null;
          return t;
        });
    return csrf ?? Promise.resolve(undefined);
  };
  /** whether a POST was refused for its CSRF token, which a sign-in elsewhere or a failed session read leaves stale */
  const staleCsrf = async (res: Response): Promise<boolean> => {
    if (res.status !== 403 || o.token || !o.session) return false;
    const body = (await res
      .clone()
      .json()
      .catch(() => null)) as { error?: unknown } | null;
    return body?.error === "bad_csrf";
  };
  const json = async (res: Response) => {
    if (res.status === 401) {
      if (o.signIn) location.replace(`${o.signIn}?next=${encodeURIComponent(location.pathname + location.search)}`);
      throw new Error("Signed out.");
    }
    if (!res.ok) throw new Error(`The objectives server answered ${res.status}.`);
    return res.json();
  };
  return {
    async bootstrap(): Promise<Bootstrap> {
      return json(await f(`${base}/v1/obj/bootstrap${org}`, { credentials, cache: "no-store", headers: { accept: "application/json", ...auth } }));
    },
    async batch(calls: Call[]): Promise<CallResult[]> {
      const body = calls.map((c) => ({ jsonrpc: "2.0", id: ++id, method: c.method, params: c.params }));
      const post = async () => {
        const t = await token();
        return f(`${base}/v1/obj/rpc${org}`, {
          method: "POST",
          credentials,
          cache: "no-store",
          headers: { accept: "application/json", "content-type": "application/json", ...auth, ...(t ? { "x-csrf-token": t } : {}) },
          body: JSON.stringify(body),
        });
      };
      let sent = await post();
      if (await staleCsrf(sent)) {
        csrf = null;
        sent = await post();
      }
      const res = (await json(sent)) as {
        id: number;
        result?: unknown;
        error?: CallResult extends infer R ? (R extends { error: infer E } ? E : never) : never;
      }[];
      const byId = new Map(res.map((r) => [r.id, r]));
      return body.map((b) => {
        const r = byId.get(b.id);
        if (!r) return { error: { code: -32603, message: "Missing response" } };
        return r.error ? { error: r.error } : { result: r.result };
      });
    },
    events(listener) {
      if (!o.events || o.token) {
        queueMicrotask(() => listener({ type: "closed" }));
        return () => {};
      }
      let socket: WebSocket | null = null;
      let closed = false;
      let delay = 1000;
      const open = () => {
        const url = new URL(o.events!, location.href);
        url.protocol = url.protocol === "https:" ? "wss:" : url.protocol === "http:" ? "ws:" : url.protocol;
        url.searchParams.set("obj", "1");
        socket = new WebSocket(url);
        socket.onopen = () => {
          delay = 1000;
          listener({ type: "open" });
        };
        socket.onmessage = (m) => {
          try {
            const e = JSON.parse(String(m.data)) as ObjStreamEvent | { type: string };
            if (isObjFrame(e)) listener(e);
          } catch {}
        };
        socket.onclose = () => {
          listener({ type: "closed" });
          delay = Math.min(delay * 2, 30000);
          if (!closed) setTimeout(open, delay);
        };
      };
      open();
      return () => {
        closed = true;
        socket?.close();
      };
    },
  };
}

/** the frames of the dashboard stream the app listens to */
export function isObjFrame(e: { type: string }): e is ObjStreamEvent {
  return e.type === "obj" || e.type === "obj_inbox" || e.type === "obj_chat";
}
