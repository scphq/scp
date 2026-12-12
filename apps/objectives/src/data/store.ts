import { createContext, useContext, useEffect, useState, useSyncExternalStore } from "react";
import { type Index, index } from "./query";
import type { Delta, IssuePatch, LiveEvent, Mutation, ObjectivesSource } from "./source";
import type { Chat, ChatMessage, DecisionContext, DecisionReason, Id, Issue, IssueDetail, Workspace } from "./types";

type Listener = () => void;

/** how long the first load waits for the event stream, so nothing between snapshot and stream is lost; after that it loads and catches up on open */
const STREAM_WAIT_MS = 2500;
const RELOAD_RETRY_MS = 1000;
const RELOAD_RETRY_MAX_MS = 30_000;

const LISTS = ["projects", "initiatives", "milestones", "updates", "cycles", "views", "states", "labels", "notifications", "actors"] as const;

function patchIssue(issue: Issue, p: IssuePatch): Issue {
  const next = { ...issue };
  for (const k of ["title", "stateId", "priority", "estimate", "due", "labelIds", "ownerId", "agentId", "milestoneId", "cycleId"] as const)
    if (p[k] !== undefined) (next as Record<string, unknown>)[k] = p[k];
  if (p.parentId !== undefined) next.parentId = p.parentId;
  if (p.projectId !== undefined) next.projectId = p.projectId;
  if (p.labelToggle) {
    const { id, on } = p.labelToggle;
    next.labelIds = on ? [...new Set([...next.labelIds, id])] : next.labelIds.filter((x) => x !== id);
  }
  next.updatedAt = new Date().toISOString();
  return next;
}

/**
 * the client's copy of the workspace. Issue edits apply at once and are replaced by the
 * server's view when it answers; a refused write reloads, so the screen never keeps it.
 */
export class Store {
  private ws: Workspace | null = null;
  private ix: Index | null = null;
  private listeners = new Set<Listener>();
  private details = new Map<Id, IssueDetail>();
  private contexts = new Map<Id, DecisionContext>();
  private ctxWanted = new Set<Id>();
  private ctxSeq = new Map<Id, number>();
  private detailSeq = new Map<Id, number>();
  private detailApplied = new Map<Id, number>();
  private chats = new Map<Id, ChatMessage[]>();
  private chatListeners = new Map<Id, Set<Listener>>();
  private detailListeners = new Map<Id, Set<Listener>>();
  private off: (() => void) | null = null;
  /** issue edits not yet confirmed, re-applied over any server view that lands first */
  private pending = new Map<Id, { seq: number; patch: IssuePatch }[]>();
  private seq = 0;
  /** deltas that arrive while a reload is in flight, replayed over its result */
  private buffered: Delta[] | null = null;
  private loads = 0;
  /** archived items by the version that archived them, so a late older view cannot bring one back */
  private gone = new Map<Id, number>();
  /** each issue's writes go out one at a time, so their responses cannot arrive out of order */
  private queues = new Map<Id, Promise<unknown>>();
  decisions: { id: Id; reason: DecisionReason }[] = [];
  live = false;
  /** the stream was open and closed: the next open catches up by reloading */
  private dropped = false;
  private onStatus: ((open: boolean) => void) | null = null;
  /** the stream opened while the first snapshot was still loading: reload once it lands */
  private catchUp = false;
  error: string | null = null;

  constructor(readonly source: ObjectivesSource) {}

  /** subscribes first and buffers, so nothing that changes while the snapshot loads is lost */
  async start(): Promise<void> {
    this.buffered = [];
    let settle: (open: boolean) => void = () => {};
    const first = new Promise<boolean>((r) => {
      settle = r;
    });
    this.onStatus = settle;
    this.off = this.source.subscribe((e) => this.receive(e));
    const ready = await Promise.race([first, new Promise<boolean>((r) => setTimeout(() => r(false), STREAM_WAIT_MS))]);
    this.onStatus = null;
    if (!ready) this.dropped = true;
    const [ws, decisions] = await Promise.all([this.source.load(), this.source.decisions()]);
    const replay = this.buffered;
    this.buffered = null;
    this.ws = ws;
    this.decisions = decisions;
    for (const d of replay) this.apply(d);
    this.emit();
    if (this.catchUp) {
      this.catchUp = false;
      void this.reload();
    }
  }

  stop(): void {
    this.off?.();
  }

  get index(): Index {
    if (!this.ix) throw new Error("Store not started");
    return this.ix;
  }

  subscribe = (l: Listener): (() => void) => {
    this.listeners.add(l);
    return () => this.listeners.delete(l);
  };

  snapshot = (): Index | null => this.ix;

  private emit(): void {
    if (this.ws) this.ix = index(this.ws, this.decisions, this.live, this.source.capabilities());
    for (const l of this.listeners) l();
  }

  private touch(id: Id): void {
    for (const l of this.detailListeners.get(id) ?? []) l();
  }

  apply(d: Delta): void {
    if (this.buffered) this.buffered.push(d);
    const ws = this.ws;
    if (!ws) return;
    if (d.removed?.length) {
      const current = (id: Id): number =>
        ws.issues.find((i) => i.id === id)?.version ?? ws.projects.find((p) => p.id === id)?.version ?? ws.initiatives.find((p) => p.id === id)?.version ?? -1;
      const valid = d.removed.filter((r) => r.version >= current(r.id));
      for (const r of valid) if ((this.gone.get(r.id) ?? -1) < r.version) this.gone.set(r.id, r.version);
      const gone = new Set(valid.map((r) => r.id));
      ws.issues = ws.issues.filter((i) => !gone.has(i.id));
      ws.projects = ws.projects.filter((p) => !gone.has(p.id));
      ws.initiatives = ws.initiatives.filter((p) => !gone.has(p.id));
    }
    if (d.spaces) {
      const keep = new Set(d.spaces.map((s) => s.id));
      ws.spaces = d.spaces;
      ws.issues = ws.issues.filter((i) => keep.has(i.spaceId));
      ws.projects = ws.projects.filter((p) => keep.has(p.spaceId));
      ws.initiatives = ws.initiatives.filter((p) => keep.has(p.spaceId));
      ws.cycles = ws.cycles.filter((c) => keep.has(c.spaceId));
    }
    if (d.views) ws.views = d.views;
    const canRestore = (id: Id, version: number) => {
      const tomb = this.gone.get(id);
      if (tomb === undefined) return true;
      // Only a fresh space snapshot can confirm visibility at the same version after not_found.
      if (version < tomb || (version === tomb && !d.spaces)) return false;
      this.gone.delete(id);
      return true;
    };
    if (d.issues?.length) {
      const at = new Map(ws.issues.map((i, k) => [i.id, k]));
      const issues = [...ws.issues];
      for (const incoming of d.issues) {
        const k = at.get(incoming.id);
        const cur = k === undefined ? undefined : issues[k];
        if (cur && incoming.version < cur.version) continue;
        if (!canRestore(incoming.id, incoming.version)) continue;
        let next = { ...incoming, body: incoming.body ?? cur?.body ?? null };
        if (incoming.blocked && !incoming.blockedBy && cur?.blockedBy) next.blockedBy = cur.blockedBy;
        for (const p of this.pending.get(incoming.id) ?? []) next = patchIssue(next, p.patch);
        if (k === undefined) issues.push(next);
        else issues[k] = next;
        this.touch(incoming.id);
      }
      ws.issues = issues;
    }
    const w = d.workspace;
    if (w) {
      for (const key of LISTS) {
        const incoming = w[key] as { id: Id }[] | undefined;
        if (!incoming) continue;
        if (key === "notifications" || key === "states" || key === "labels") {
          (ws as unknown as Record<string, unknown>)[key] = incoming;
          continue;
        }
        const list = [...(ws[key] as { id: Id; version?: number }[])];
        for (const x of incoming as { id: Id; version?: number }[]) {
          const k = list.findIndex((y) => y.id === x.id);
          if (x.version !== undefined) {
            if (k >= 0 && (list[k]!.version ?? -1) > x.version) continue;
            if (!canRestore(x.id, x.version)) continue;
          }
          if (k >= 0) list[k] = x;
          else list.push(x);
        }
        (ws as unknown as Record<string, unknown>)[key] = list;
      }
      if (w.unread !== undefined) ws.unread = w.unread;
    }
    this.emit();
  }

  async mutate(m: Mutation): Promise<Delta> {
    const ws = this.ws;
    if (!ws) throw new Error("Store not started");
    const mine = ++this.seq;
    if (m.op === "issue.update") {
      for (const id of m.ids) this.pending.set(id, [...(this.pending.get(id) ?? []), { seq: mine, patch: m.patch }]);
      ws.issues = ws.issues.map((i) => (m.ids.includes(i.id) ? patchIssue(i, m.patch) : i));
      for (const id of m.ids) this.touch(id);
      this.emit();
    }
    const settle = () => {
      if (m.op !== "issue.update") return;
      for (const id of m.ids) {
        const left = (this.pending.get(id) ?? []).filter((p) => p.seq !== mine);
        if (left.length) this.pending.set(id, left);
        else this.pending.delete(id);
      }
    };
    if (m.op === "inbox.mark") {
      const now = new Date().toISOString();
      ws.notifications = ws.notifications.map((n) =>
        m.ids === "all" || m.ids.includes(n.id)
          ? {
              ...n,
              ...(m.read !== undefined ? { readAt: m.read ? now : null } : {}),
              ...(m.archived !== undefined ? { archivedAt: m.archived ? now : null } : {}),
              ...(m.snoozeUntil !== undefined ? { snoozedUntil: m.snoozeUntil } : {}),
            }
          : n,
      );
      this.emit();
    }
    if (m.op === "view.delete") {
      ws.views = ws.views.filter((v) => v.id !== m.id);
      this.emit();
    }
    try {
      const d = await this.inOrder(m.op === "issue.update" ? m.ids : [], () => this.source.mutate(m));
      settle();
      this.apply(d);
      if (
        m.op === "comment.create" ||
        m.op === "relation.create" ||
        m.op === "relation.delete" ||
        m.op === "link.create" ||
        m.op === "issue.update" ||
        m.op === "agent.wake" ||
        m.op === "agent.ask"
      ) {
        const ids = m.op === "issue.update" ? m.ids : m.op === "relation.create" ? [m.fromId, m.toId] : [m.issueId];
        for (const id of ids) {
          if (this.details.has(id)) void this.loadDetail(id);
          if (this.ctxWanted.has(id)) void this.loadContext(id);
        }
      }
      return d;
    } catch (e) {
      settle();
      this.error = e instanceof Error ? e.message : "The change did not save.";
      await this.reload();
      throw e;
    }
  }

  private inOrder<T>(ids: Id[], run: () => Promise<T>): Promise<T> {
    if (!ids.length) return run();
    const before = Promise.all(ids.map((id) => this.queues.get(id)).filter((p) => !!p)).catch(() => {});
    const next = before.then(run);
    const tail = next.catch(() => {});
    for (const id of ids) this.queues.set(id, tail);
    void tail.then(() => {
      for (const id of ids) if (this.queues.get(id) === tail) this.queues.delete(id);
    });
    return next;
  }

  async reload(): Promise<void> {
    const mine = ++this.loads;
    this.buffered ??= [];
    const [ws, decisions] = await Promise.all([this.source.load(), this.source.decisions()]);
    if (mine !== this.loads) return;
    const replay = this.buffered;
    this.buffered = null;
    this.ws = ws;
    this.decisions = decisions;
    for (const d of replay) this.apply(d);
    for (const id of this.details.keys()) void this.loadDetail(id);
    for (const id of this.ctxWanted) void this.loadContext(id);
    for (const [id, l] of this.chatListeners) if (l.size) void this.loadChat(id);
    this.emit();
  }

  /** a reload after a reconnect, retried while the stream stays open and no newer reload started, so a failed read never leaves the store behind */
  private async reloadLive(): Promise<void> {
    for (let wait = RELOAD_RETRY_MS; ; wait = Math.min(wait * 2, RELOAD_RETRY_MAX_MS)) {
      const mine = this.loads + 1;
      try {
        await this.reload();
        return;
      } catch {
        await new Promise((r) => setTimeout(r, wait));
        if (!this.live || this.loads !== mine) return;
      }
    }
  }

  receive(e: LiveEvent): void {
    if (e.kind === "status") {
      this.onStatus?.(e.open);
      const reconnect = e.open && this.dropped && this.ws !== null;
      if (e.open && this.dropped && this.ws === null) this.catchUp = true;
      if (!e.open && this.live) this.dropped = true;
      if (e.open) this.dropped = false;
      this.live = e.open;
      this.emit();
      if (reconnect) void this.reloadLive();
      return;
    }
    if (e.kind === "decisions") {
      void this.source.decisions().then((d) => {
        this.decisions = d;
        this.emit();
      });
      return;
    }
    if (e.kind === "caps") {
      this.emit();
      return;
    }
    if (e.kind === "chat") {
      const list = this.chats.get(e.chat) ?? [];
      if (!list.some((m) => m.seq === e.message.seq))
        this.chats.set(
          e.chat,
          [...list, e.message].sort((a, b) => a.seq - b.seq),
        );
      for (const l of this.chatListeners.get(e.chat) ?? []) l();
      return;
    }
    this.apply(e.delta);
    if (e.issueId && this.details.has(e.issueId)) void this.loadDetail(e.issueId);
    if (e.issueId && this.ctxWanted.has(e.issueId)) void this.loadContext(e.issueId);
  }

  context(id: Id): DecisionContext | undefined {
    return this.contexts.get(id);
  }

  /** the newest read wins: an older answer that lands later is dropped */
  async loadContext(id: Id): Promise<void> {
    this.ctxWanted.add(id);
    const mine = (this.ctxSeq.get(id) ?? 0) + 1;
    this.ctxSeq.set(id, mine);
    const c = await this.source.context(id);
    if (this.ctxSeq.get(id) !== mine) return;
    this.contexts.set(id, c);
    this.touch(id);
  }

  chatMessages(id: Id): ChatMessage[] {
    return this.chats.get(id) ?? [];
  }

  /** streamed messages arrive by event; a read fills any gap, by seq */
  async loadChat(id: Id): Promise<Chat["state"]> {
    const r = await this.source.chatMessages(id, 0);
    const have = this.chats.get(id) ?? [];
    const seen = new Set(have.map((m) => m.seq));
    this.chats.set(
      id,
      [...have, ...r.messages.filter((m) => !seen.has(m.seq))].sort((a, b) => a.seq - b.seq),
    );
    for (const l of this.chatListeners.get(id) ?? []) l();
    return r.state;
  }

  subscribeChat(id: Id, l: Listener): () => void {
    let set = this.chatListeners.get(id);
    if (!set) {
      set = new Set();
      this.chatListeners.set(id, set);
    }
    set.add(l);
    return () => set.delete(l);
  }

  detail(id: Id): IssueDetail | undefined {
    return this.details.get(id);
  }

  async loadDetail(id: Id): Promise<void> {
    const mine = (this.detailSeq.get(id) ?? 0) + 1;
    this.detailSeq.set(id, mine);
    const d = await this.source.detail(id);
    if ((this.detailApplied.get(id) ?? 0) > mine) return;
    this.detailApplied.set(id, mine);
    this.details.set(id, d);
    this.touch(id);
  }

  subscribeDetail(id: Id, l: Listener): () => void {
    let set = this.detailListeners.get(id);
    if (!set) {
      set = new Set();
      this.detailListeners.set(id, set);
    }
    set.add(l);
    return () => set.delete(l);
  }
}

export const StoreContext = createContext<Store | null>(null);

export function useStore(): Store {
  const s = useContext(StoreContext);
  if (!s) throw new Error("No store");
  return s;
}

export function useIndex(): Index {
  const store = useStore();
  const ix = useSyncExternalStore(store.subscribe, store.snapshot, store.snapshot);
  if (!ix) throw new Error("Store not ready");
  return ix;
}

export function useDetail(id: Id): IssueDetail | undefined {
  const store = useStore();
  const [, bump] = useState(0);
  useEffect(() => {
    const off = store.subscribeDetail(id, () => bump((n) => n + 1));
    if (!store.detail(id)) void store.loadDetail(id);
    return off;
  }, [store, id]);
  return store.detail(id);
}

export function useDecisionContext(id: Id): DecisionContext | undefined {
  const store = useStore();
  const [, bump] = useState(0);
  useEffect(() => {
    const off = store.subscribeDetail(id, () => bump((n) => n + 1));
    void store.loadContext(id);
    return off;
  }, [store, id]);
  return store.context(id);
}

export function useChatMessages(id: Id | null): ChatMessage[] {
  const store = useStore();
  const [, bump] = useState(0);
  useEffect(() => {
    if (!id) return;
    const off = store.subscribeChat(id, () => bump((n) => n + 1));
    void store.loadChat(id);
    return off;
  }, [store, id]);
  return id ? store.chatMessages(id) : [];
}
