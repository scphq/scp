/**
 * A reference external objectives provider (SPEC appendix I): JSON-RPC over HTTP around the default engine on its own SQLite store. It learns
 * principals from the callers the host names, and reports events and messages on its long-poll stream.
 *
 *   bun packages/conformance/src/objectives/reference-provider.ts --port 8799 --secret-env MY_SECRET
 */
import { Database } from "bun:sqlite";
import { createHash } from "node:crypto";
import {
  type ObjCaller,
  type ObjHost,
  type ObjLimits,
  Objectives,
  type ObjPrincipalView,
  type ObjProviderCaller,
  type ObjProviderFrame,
  RelayError,
} from "@scp-dev/core";

export interface ReferenceProvider {
  url: string;
  secret: string;
  /** runs the chat upkeep its timer runs every minute: idle chats end, retained ones are purged, old asks expire */
  sweep(): void;
  /** while set, its principals endpoint answers 503, as a provider that is briefly down for them */
  failPrincipals: boolean;
  /** while set, the host's own calls (caller `system`) answer 503 */
  failHostCalls: boolean;
  /** while set, the host's own calls run but their answers are lost (503) */
  dropHostAnswers: boolean;
  /** while set, the event stream answers no frames, as a stream that lags */
  holdFrames: boolean;
  /** milliseconds a host call of each named method waits before the engine runs it */
  hostDelays: Record<string, number>;
  stop(): void;
}

export function startReferenceProvider(options: { port?: number; secret: string; now?: () => number; limits?: Partial<ObjLimits> }): ReferenceProvider {
  const db = new Database(":memory:");
  const principals = new Map<string, ObjPrincipalView>();
  /** the host's principal records (Appendix I, principals): parents, trees, groups, administered trees and groups, endpoint state */
  const records = new Map<string, Record<string, unknown>>();
  const ancestors = (id: string): string[] => {
    const out: string[] = [];
    let cur = records.get(id)?.parent as string | null | undefined;
    while (cur && !out.includes(cur) && out.length < 32) {
      out.push(cur);
      cur = records.get(cur)?.parent as string | null | undefined;
    }
    return out;
  };
  const PARTS = ["objectives.context", "objectives.cycles", "objectives.views", "objectives.ask", "objectives.chat", "objectives.wake"];
  const frames: { cursor: number; frame: ObjProviderFrame }[] = [];
  let cursor = 0;
  const waiters = new Set<() => void>();
  const push = (frame: ObjProviderFrame) => {
    frames.push({ cursor: ++cursor, frame });
    if (frames.length > 10_000) frames.splice(0, frames.length - 10_000);
    for (const w of waiters) w();
    waiters.clear();
  };
  let engine!: Objectives;
  const callerOf = (id: string): ObjCaller => ({
    principal: id,
    kind: principals.get(id)?.kind === "agent" ? "agent" : "human",
    steward: records.get(id)?.steward === true,
  });
  const host: ObjHost = {
    home: () => "local",
    isHome: (s) => s === "local" || s === "me",
    now: options.now ?? Date.now,
    hash: (v) => createHash("sha256").update(v).digest("hex"),
    principal: (id) => principals.get(id) ?? null,
    resolve: (input) => {
      const handle = input.replace(/^(local|me)\//, "");
      for (const p of principals.values()) if (p.id === input || p.name === handle || p.address === input) return p.id;
      return null;
    },
    ancestors: (id) => ancestors(id),
    authority: (a, b) => {
      if (ancestors(b).includes(a)) return true;
      const w = records.get(a);
      const d = records.get(b);
      if (!w || !d) return false;
      return (
        (w.admin_trees as string[] | undefined)?.includes(d.tree as string) === true ||
        ((w.admin_groups as string[] | undefined) ?? []).some((g) => ((d.groups as string[] | undefined) ?? []).includes(g))
      );
    },
    steward: (id) => records.get(id)?.steward === true,
    myAgents: () => [...principals.values()].filter((p) => p.kind === "agent").map((p) => p.id),
    secret: (t) => (/scp_[a-z]_[A-Za-z0-9]{8,}/.test(t) ? "credential" : null),
    redact: (t) => t,
    endpoint: (id) => (records.get(id)?.endpoint as ReturnType<ObjHost["endpoint"]>) ?? null,
    request: (d) => {
      const id = `ref-${cursor + 1}`;
      push({ type: "message", id, from: d.actor, to: d.to, kind: d.kind, text: d.text, thread: d.thread, via: d.via, obj: d.obj });
      return { id };
    },
    deliver: (d) => {
      for (const to of d.to)
        push({
          type: "message",
          id: `ref-${cursor + 1}-${to}`,
          from: d.actor,
          to,
          kind: "status",
          text: d.text,
          thread: `obj:${d.obj.item}`,
          via: d.via,
          obj: d.obj,
        });
    },
    emit: (e) => {
      const readers = [...principals.keys()].filter((id) => engine.sees(callerOf(id), e.space));
      const state = e.item
        ? (db.query("SELECT state_cat, archived_at FROM obj_items WHERE id = ?").get(e.item) as { state_cat: string; archived_at: number | null } | null)
        : null;
      const groups = new Map<string, { event: typeof e.event; readers: string[] }>();
      for (const id of readers) {
        const event = engine.eventFor(callerOf(id), e.event);
        const key = event === e.event ? "" : JSON.stringify(event);
        const group = groups.get(key) ?? { event, readers: [] };
        group.readers.push(id);
        groups.set(key, group);
      }
      if (!groups.has("")) groups.set("", { event: e.event, readers: [] });
      for (const group of [groups.get("")!, ...[...groups].filter(([k]) => k).map(([, g]) => g)])
        push({
          type: "event",
          space: e.event.space,
          seq: e.seq,
          event: group.event,
          readers: group.readers,
          ...(state
            ? {
                item: {
                  id: e.item,
                  state_category: state.state_cat,
                  archived_at: state.archived_at === null ? null : new Date(state.archived_at).toISOString(),
                } as never,
              }
            : {}),
        });
    },
    startChat: (c) =>
      push({
        type: "chat_start",
        chat: c.chat,
        source: c.source,
        endpoint: c.endpoint,
        mode: c.mode,
        seed: c.seed,
        item: c.item,
        at_seq: c.at_seq,
        token: c.token,
      }),
    endChat: (c) => push({ type: "chat_end", chat: c.chat }),
    chatMessage: (m) => {
      const readers = [...principals.keys()].filter((id) => engine.chatReader(callerOf(id), m.chat));
      push({ type: "chat_message", chat: m.chat, message: m.message, readers });
    },
    purgeThread: (thread) => push({ type: "purge", thread }),
  };
  engine = new Objectives(
    { all: <T>(q: string, ...p: (string | number | null)[]) => db.query(q).all(...p) as T[] },
    (fn) => db.transaction(fn)(),
    host,
    options.limits,
  );
  engine.migrate();
  const control = { failPrincipals: false, failHostCalls: false, dropHostAnswers: false, holdFrames: false };
  const hostDelays: Record<string, number> = {};
  const sweeper = setInterval(() => engine.sweepChats(), 60_000);
  sweeper.unref?.();
  const json = (body: unknown, status = 200) => Response.json(body, { status });
  const server = Bun.serve({
    port: options.port ?? 0,
    hostname: "127.0.0.1",
    async fetch(request) {
      if (request.headers.get("authorization") !== `Bearer ${options.secret}`) return json({ error: "unauthorized" }, 401);
      const url = new URL(request.url);
      if (url.pathname === "/capabilities") return json({ capabilities: PARTS, limits: engine.limits });
      if (url.pathname === "/principals" && request.method === "POST") {
        if (control.failPrincipals) return json({ error: "unavailable" }, 503);
        const body = (await request.json()) as { principals?: Record<string, unknown>[] };
        for (const r of body.principals ?? []) {
          if (typeof r.id !== "string") continue;
          records.set(r.id, r);
          principals.set(r.id, {
            id: r.id,
            kind: r.kind === "agent" ? "agent" : "human",
            address: (r.address as string | null) ?? null,
            name: String(r.name ?? r.id),
          });
        }
        return json({ ok: true });
      }
      if (url.pathname === "/events") {
        const after = Number(url.searchParams.get("after") || 0);
        if (control.holdFrames) {
          await new Promise((r) => setTimeout(r, 200));
          return json({ frames: [], cursor: String(after) });
        }
        const wait = Math.min(Number(url.searchParams.get("wait_s") || 0), 25) * 1000;
        if (!frames.some((f) => f.cursor > after) && wait > 0)
          await new Promise<void>((resolve) => {
            const timer = setTimeout(resolve, wait);
            waiters.add(() => {
              clearTimeout(timer);
              resolve();
            });
          });
        if (control.holdFrames) return json({ frames: [], cursor: String(after) });
        return json({ frames: frames.filter((f) => f.cursor > after).map((f) => f.frame), cursor: String(cursor) });
      }
      if (url.pathname !== "/rpc" || request.method !== "POST") return json({ error: "not_found" }, 404);
      let caller: ObjProviderCaller;
      try {
        caller = JSON.parse(request.headers.get("x-scp-obj-caller") ?? "") as ObjProviderCaller;
      } catch {
        return json({ error: "no caller" }, 400);
      }
      if (caller.principal !== "system" && !principals.has(caller.principal))
        principals.set(caller.principal, {
          id: caller.principal,
          kind: caller.kind,
          address: caller.kind === "agent" ? `local/${caller.name}` : caller.kind === "human" ? "local/" : null,
          name: caller.name,
        });
      if (control.failHostCalls && caller.principal === "system") return json({ error: "unavailable" }, 503);
      const body = (await request.json()) as { id?: unknown; method?: unknown; params?: unknown };
      const asked: ObjCaller = {
        principal: caller.principal,
        kind: caller.kind,
        steward: caller.steward,
        ...(caller.read_only ? { readOnly: true } : {}),
      };
      const delay = caller.principal === "system" ? hostDelays[String(body.method)] : undefined;
      if (delay) await new Promise((r) => setTimeout(r, delay));
      try {
        const { wait_s: _, ...params } = (body.params ?? {}) as Record<string, unknown>;
        const result = engine.call(asked, String(body.method), params);
        if (control.dropHostAnswers && caller.principal === "system") return json({ error: "unavailable" }, 503);
        return json({ jsonrpc: "2.0", id: body.id ?? null, result });
      } catch (error) {
        if (!(error instanceof RelayError)) throw error;
        return json({
          jsonrpc: "2.0",
          id: body.id ?? null,
          error: { code: error.code === "invalid_params" ? -32602 : -32000, message: error.message, data: { ...error.detail, code: error.code } },
        });
      }
    },
  });
  return {
    url: `http://127.0.0.1:${server.port}`,
    secret: options.secret,
    sweep: () => engine.sweepChats(),
    hostDelays,
    get failPrincipals() {
      return control.failPrincipals;
    },
    set failPrincipals(on: boolean) {
      control.failPrincipals = on;
    },
    get failHostCalls() {
      return control.failHostCalls;
    },
    set failHostCalls(on: boolean) {
      control.failHostCalls = on;
    },
    get holdFrames() {
      return control.holdFrames;
    },
    set holdFrames(on: boolean) {
      control.holdFrames = on;
    },
    get dropHostAnswers() {
      return control.dropHostAnswers;
    },
    set dropHostAnswers(on: boolean) {
      control.dropHostAnswers = on;
    },
    stop: () => {
      clearInterval(sweeper);
      server.stop(true);
    },
  };
}

if (import.meta.main) {
  const args = process.argv.slice(2);
  const port = Number(args[args.indexOf("--port") + 1] || 8799);
  const env = args.includes("--secret-env") ? args[args.indexOf("--secret-env") + 1]! : "SCP_OBJECTIVES_SECRET";
  const secret = process.env[env];
  if (!secret) throw new Error(`set ${env} to the provider's secret`);
  const p = startReferenceProvider({ port, secret });
  console.log(`objectives reference provider on ${p.url}`);
}
