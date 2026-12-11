import { evalFilter, URGENCY } from "./filter";
import { seed } from "./mock-seed";
import type { Call, CallResult, Transport } from "./transport";
import type {
  AskResult,
  Bootstrap,
  ChatMessage,
  ChatView,
  ContextView,
  CommentView,
  CycleView,
  EventView,
  ItemView,
  LabelView,
  LinkView,
  MilestoneView,
  NotificationView,
  ObjStreamEvent,
  PrincipalView,
  Principals,
  RelationView,
  Rollup,
  SortKey,
  SpaceView,
  StateView,
  UpdateView,
  ViewView,
  WakeResult,
  WakeState,
  WireFilter,
} from "./wire";

export interface MockOptions {
  /** generated issues on top of the curated set, for scale runs */
  issues?: number;
  /** the clock the data is laid out around; fixed so screenshots are stable */
  now?: string;
  /** simulated latency per HTTP round trip, ms */
  latency?: number;
  /** agents tick their presence on a timer */
  live?: boolean;
  /** how long a wake, an answer and each streamed chunk take, ms */
  wakeMs?: number;
  replyMs?: number;
  chatStartMs?: number;
}

export const MOCK_NOW = "2026-12-09T10:00:00.000Z";

/** the mock's own record of an agent's live state; a real server reports it in `obj_context` */
export interface AgentStatus {
  id: string;
  harness: string | null;
  presence: "online" | "idle" | "offline" | "hibernated";
  status: { state: "working" | "waiting" | "blocked" | "done"; note: string } | null;
}

export interface MockDb {
  org: { handle: string; name: string };
  me: string;
  principals: Map<string, PrincipalView>;
  agentStatus: Map<string, AgentStatus>;
  spaces: SpaceView[];
  cycles: CycleView[];
  items: Map<string, ItemView>;
  comments: CommentView[];
  relations: MockRelation[];
  links: LinkView[];
  milestones: MilestoneView[];
  updates: UpdateView[];
  views: ViewView[];
  notifications: NotificationView[];
  events: EventView[];
  subs: Map<string, Set<string>>;
  chats: ChatView[];
  /** an agent's spawn parent */
  parents: Map<string, string>;
}

export interface MockRelation {
  id: string;
  type: "blocks" | "related" | "duplicate";
  from: string;
  to: string;
  created_by: string;
  created_at: string;
}

class Failure extends Error {
  constructor(
    readonly code: number,
    readonly kind: string,
    message: string,
  ) {
    super(message);
  }
}

const notFound = () => new Failure(-32004, "not_found", "Not found.");
const invalid = (m: string) => new Failure(-32602, "invalid_params", m);
const MUTATING = new Set(["obj_create", "obj_update", "obj_claim", "obj_release", "obj_put", "obj_rm", "obj_subscribe", "obj_inbox_mark", "obj_batch"]);

/**
 * an in-memory server for the objectives HTTP surface, with the contract's shapes and
 * semantics as far as the UI needs them. Pages and tests run on it until the real relay
 * serves the routes; switching is a transport swap.
 */
export class MockServer implements Transport {
  readonly db: MockDb;
  private listeners = new Set<(e: ObjStreamEvent | { type: "open" | "closed" }) => void>();
  private seq = 0;
  private clock: number;
  private timer: ReturnType<typeof setInterval> | undefined;

  constructor(private options: MockOptions = {}) {
    this.clock = Date.parse(options.now ?? MOCK_NOW);
    this.db = seed(this.clock, options.issues ?? 0);
  }

  /** the mock's clock, which the pages read so new things say "now" */
  get time(): number {
    return this.clock;
  }

  private now(): string {
    this.clock += 1000;
    return new Date(this.clock).toISOString();
  }

  private today(): string {
    return new Date(this.clock).toISOString().slice(0, 10);
  }

  private newId(prefix: string): string {
    return `${prefix}${this.clock.toString(36).padStart(9, "0")}${(++this.seq).toString(16).padStart(16, "0")}`;
  }

  private async wait(): Promise<void> {
    if (this.options.latency) await new Promise((r) => setTimeout(r, this.options.latency));
  }

  async bootstrap(): Promise<Bootstrap> {
    await this.wait();
    const me = this.db.principals.get(this.db.me)!;
    return structuredClone({
      me,
      member: { id: me.id.slice(3), name: me.name, role: "owner" as const },
      spaces: this.db.spaces.map((s) => this.spaceView(s)),
      views: this.db.views.filter((v) => v.space === null),
      unread: this.unread(),
      limits: { objPageMax: 200, objBatchOps: 100, objFilterNodes: 64 },
    });
  }

  async batch(calls: Call[]): Promise<CallResult[]> {
    await this.wait();
    if (calls.length > 20) return calls.map(() => ({ error: { code: -32602, message: "A batch holds at most 20 calls." } }));
    return calls.map((c) => {
      try {
        return { result: structuredClone(this.dispatch(c.method, c.params)) };
      } catch (e) {
        if (e instanceof Failure) return { error: { code: e.code, message: e.message, data: { error: e.kind } } };
        return { error: { code: -32603, message: e instanceof Error ? e.message : "internal" } };
      }
    });
  }

  events(listener: (e: ObjStreamEvent | { type: "open" | "closed" }) => void): () => void {
    this.listeners.add(listener);
    queueMicrotask(() => listener({ type: "open" }));
    if (this.options.live && !this.timer) {
      let k = 0;
      this.timer = setInterval(() => {
        const agents = [...this.db.agentStatus.values()];
        const a = agents[k++ % agents.length]!;
        a.presence = a.presence === "online" ? "idle" : "online";
        const p = this.db.principals.get(a.id);
        if (p) p.presence = a.presence;
      }, 4000);
    }
    return () => {
      this.listeners.delete(listener);
      if (this.listeners.size === 0 && this.timer) {
        clearInterval(this.timer);
        this.timer = undefined;
      }
    };
  }

  private publish(e: ObjStreamEvent): void {
    for (const l of this.listeners) l(structuredClone(e));
  }

  private dispatch(method: string, p: Record<string, unknown>): unknown {
    this.parentSet = null;
    switch (method) {
      case "obj_spaces":
        return { spaces: this.db.spaces.map((s) => this.spaceView(s)), principals: this.principalsOf([]) };
      case "obj_items":
        return this.items(p);
      case "obj_get":
        return this.get(p);
      case "obj_create":
        return this.view(this.create(p));
      case "obj_update":
        return this.view(this.update(p));
      case "obj_claim": {
        const item = this.item(p.item);
        return this.view(this.update({ item: item.id, set: { agent: p.release ? null : this.db.me } }));
      }
      case "obj_put":
        return this.put(p);
      case "obj_rm":
        return this.rm(p);
      case "obj_records":
        return this.records(p);
      case "obj_subscribe": {
        const item = this.item(p.item);
        const set = this.db.subs.get(item.id) ?? new Set();
        if (p.on === false) set.delete(this.db.me);
        else set.add(this.db.me);
        this.db.subs.set(item.id, set);
        return { subscribed: p.on !== false };
      }
      case "obj_events": {
        const space = this.space(p.space);
        const after = typeof p.after === "number" ? p.after : 0;
        const events = this.db.events.filter((e) => e.space === space.address && e.seq > after && (!p.item || e.item === this.item(p.item).id));
        const limit = Math.min(500, Number(p.limit ?? 500));
        return { events: events.slice(0, limit), cursor: null, principals: this.principalsOf(events.map((e) => e.actor)) };
      }
      case "obj_context":
        return this.context(p);
      case "obj_wake": {
        const item = this.item(p.item);
        const now = Date.now();
        const last = this.lastWake.get(item.id) ?? 0;
        if (!p.fresh && now - last < 60_000) throw new Failure(-32029, "rate_limited", "One wake per minute per item.");
        this.lastWake.set(item.id, now);
        return this.wake(item, "explicit", p.fresh === true);
      }
      case "obj_ask":
        return this.ask(this.item(p.item), String(p.text ?? ""));
      case "obj_chat_start":
        return this.chatStart(p);
      case "obj_chat_send":
        return this.chatSend(p);
      case "obj_chat_messages": {
        const chat = this.chatOf(p.chat);
        const after = Number(p.after ?? 0);
        const messages = (this.chatMessages.get(chat.id) ?? []).filter((m) => m.seq > after);
        return { messages, next: messages.at(-1)?.seq ?? after, state: chat.state };
      }
      case "obj_chat_end":
        return this.chatEnd(p);
      case "obj_chats": {
        const item = this.item(p.item);
        return { chats: this.db.chats.filter((c) => c.item === item.id).map((c) => this.chatSeen(c)) };
      }
      case "obj_inbox": {
        const list = this.db.notifications
          .filter((n) => n.principal === this.db.me && (p.archived ? !!n.archived_at : !n.archived_at) && (!p.unread || !n.read_at))
          .sort((a, b) => b.created_at.localeCompare(a.created_at));
        return { notifications: list, unread: this.unread(), cursor: null, principals: this.principalsOf(list.map((n) => n.actor)) };
      }
      case "obj_inbox_mark": {
        const ids = Array.isArray(p.ids) ? (p.ids as string[]) : null;
        let updated = 0;
        for (const n of this.db.notifications) {
          if (n.principal !== this.db.me || (ids && !ids.includes(n.id)) || (!ids && !p.all)) continue;
          if (p.read !== undefined) n.read_at = p.read ? this.now() : null;
          if (p.archived !== undefined) n.archived_at = p.archived ? this.now() : null;
          if (p.snooze_until !== undefined) n.snoozed_until = (p.snooze_until as string | null) ?? null;
          updated++;
        }
        this.publish({ type: "obj_inbox", at: this.now(), unread: this.unread() });
        return { updated };
      }
      case "obj_batch": {
        const ops = p.ops as Call[];
        if (ops.length > 100) throw new Failure(-32005, "too_large", "objBatchOps: 100 operations per batch.");
        const results: unknown[] = [];
        const ref = (v: unknown): unknown => {
          if (typeof v === "string") {
            const m = /^\$(\d+)(?:\.(\w+))?$/.exec(v);
            if (m) return (results[Number(m[1])] as Record<string, unknown>)[m[2] ?? "id"];
          }
          if (Array.isArray(v)) return v.map(ref);
          if (v && typeof v === "object") return Object.fromEntries(Object.entries(v).map(([k, x]) => [k, ref(x)]));
          return v;
        };
        for (const op of ops) {
          if (!MUTATING.has(op.method) || op.method === "obj_batch") throw invalid("obj_batch takes mutating methods only.");
          results.push(this.dispatch(op.method, ref(op.params) as Record<string, unknown>));
        }
        return { results };
      }
      default:
        throw new Failure(-32601, "method_not_found", `Unknown method ${method}.`);
    }
  }

  private unread(): number {
    return this.db.notifications.filter((n) => n.principal === this.db.me && !n.read_at && !n.archived_at).length;
  }

  space(ref: unknown): SpaceView {
    const s = this.db.spaces.find((x) => x.id === ref || x.address === ref || x.slug === ref || `${this.db.org.handle}/${x.slug}` === ref);
    if (!s) throw notFound();
    return s;
  }

  item(ref: unknown): ItemView {
    if (typeof ref !== "string") throw invalid("item is required.");
    const byId = this.db.items.get(ref);
    if (byId) return byId;
    const short = ref.split("/").pop()!.toUpperCase();
    for (const i of this.db.items.values()) if (i.short_id === short) return i;
    throw notFound();
  }

  private spaceView(s: SpaceView): SpaceView {
    const items = [...this.db.items.values()].filter((i) => i.space === s.address && !i.archived_at);
    return {
      ...s,
      counts: { items: items.length, open: items.filter((i) => !["completed", "canceled"].includes(i.state_category)).length },
      current_cycle: this.db.cycles.find((c) => c.space === s.address && c.status === "current") ?? null,
    };
  }

  principalsOf(ids: (string | null | undefined)[]): Principals {
    const out: Principals = {};
    for (const id of ids) {
      if (!id) continue;
      const p = this.db.principals.get(id);
      if (p) out[id] = p;
    }
    return out;
  }

  private parentSet: Set<string> | null = null;
  /** a wake in flight, until the agent comes online */
  private wakeOf = new Map<string, WakeState>();
  private lastWake = new Map<string, number>();
  private chatMessages = new Map<string, ChatMessage[]>();

  private parents(): Set<string> {
    this.parentSet ??= new Set([...this.db.items.values()].map((i) => i.parent).filter((x): x is string => !!x));
    return this.parentSet;
  }

  private ancestors(item: ItemView): string[] {
    const out: string[] = [];
    let p = item.parent;
    while (p) {
      out.push(p);
      p = this.db.items.get(p)?.parent ?? null;
    }
    return out;
  }

  private descendantIssues(id: string): ItemView[] {
    return [...this.db.items.values()].filter((i) => i.kind === "issue" && !i.archived_at && this.ancestors(i).includes(id));
  }

  private rollupOf(issues: ItemView[]): Rollup {
    const r: Rollup = { issues: 0, completed: 0, started: 0, canceled: 0, points: 0, points_completed: 0, points_started: 0, points_canceled: 0, progress: 0 };
    for (const i of issues) {
      const w = i.estimate ?? 1;
      r.issues++;
      r.points += w;
      if (i.state_category === "completed") {
        r.completed++;
        r.points_completed += w;
      } else if (i.state_category === "started") {
        r.started++;
        r.points_started += w;
      } else if (i.state_category === "canceled") {
        r.canceled++;
        r.points_canceled += w;
      }
    }
    const denom = r.points - r.points_canceled;
    r.progress = denom ? r.points_completed / denom : 0;
    return r;
  }

  private isBlocked(id: string): boolean {
    return this.db.relations.some(
      (r) => r.type === "blocks" && r.to === id && !["completed", "canceled"].includes(this.db.items.get(r.from)?.state_category ?? "completed"),
    );
  }

  view(i: ItemView, withBody = true): ItemView {
    const out: ItemView = {
      ...i,
      subscribers: this.db.subs.get(i.id)?.size ?? 0,
      subscribed: this.db.subs.get(i.id)?.has(this.db.me) ?? false,
      blocked: this.isBlocked(i.id),
      relations_count: this.db.relations.filter((r) => r.from === i.id || r.to === i.id).length,
      comments_count: this.db.comments.filter((c) => c.item === i.id).length,
      links_count: this.db.links.filter((l) => l.item === i.id).length,
    };
    if (i.kind === "issue") {
      const project = this.ancestors(i)
        .map((a) => this.db.items.get(a))
        .find((x) => x?.kind === "project");
      out.project = project?.id ?? null;
      out.overdue = !!i.due && i.due < this.today() && !["completed", "canceled"].includes(i.state_category);
    } else {
      out.overdue = !!i.target_on && i.target_on < this.today() && !["completed", "canceled"].includes(i.state_category);
    }
    if (i.kind === "project") out.rollup = this.rollupOf(this.descendantIssues(i.id));
    if (i.kind === "initiative") {
      out.projects = [...this.db.items.values()].filter((p) => p.kind === "project" && p.initiatives?.includes(i.id)).map((p) => p.id);
      const linked = new Set(out.projects);
      const top = out.projects.filter((pid) => !this.ancestors(this.db.items.get(pid)!).some((a) => linked.has(a)));
      out.rollup = this.rollupOf(top.flatMap((pid) => this.descendantIssues(pid)));
      out.hidden_projects = 0;
    }
    if (i.kind === "issue" && this.parents().has(i.id)) out.rollup = this.rollupOf(this.descendantIssues(i.id));
    if (!withBody) {
      out.excerpt = (i.body ?? "").slice(0, 200);
      delete out.body;
    }
    return out;
  }

  private ctx(i: ItemView) {
    return {
      me: this.db.me,
      today: this.today(),
      get: (field: string): unknown => {
        switch (field) {
          case "project":
            return (
              this.ancestors(i)
                .map((a) => this.db.items.get(a))
                .find((x) => x?.kind === "project")?.id ?? null
            );
          case "blocked":
            return this.isBlocked(i.id);
          case "subscribed":
            return this.db.subs.get(i.id)?.has(this.db.me) ?? false;
          case "needs_human":
            return this.state(i)?.needs_human ?? false;
          case "space":
            return i.space;
          case "item":
            return i.id;
          case "initiative":
            return i.kind === "project" ? (i.initiatives ?? []) : [];
          case "blocking":
            return this.db.relations.some((r) => r.type === "blocks" && r.from === i.id);
          case "archived":
            return !!i.archived_at;
          case "cycle":
            return i.cycle ?? null;
          default:
            return (i as unknown as Record<string, unknown>)[field] ?? null;
        }
      },
      under: (field: string, id: string): boolean => {
        const target =
          field === "project"
            ? (this.ancestors(i)
                .map((a) => this.db.items.get(a))
                .find((x) => x?.kind === "project")?.id ?? null)
            : field === "parent"
              ? i.parent
              : i.id;
        if (!target) return false;
        if (target === id) return true;
        return this.ancestors(this.db.items.get(target) ?? i).includes(id) || (field !== "item" && this.ancestors(i).includes(id));
      },
    };
  }

  private state(i: ItemView): StateView | undefined {
    return this.db.spaces.find((s) => s.address === i.space)?.states.find((s) => s.id === i.state);
  }

  private decisions(): { item: ItemView; reason: NonNullable<ItemView["decision_reason"]>; group: number }[] {
    const me = this.db.me;
    const out: { item: ItemView; reason: NonNullable<ItemView["decision_reason"]>; group: number }[] = [];
    const mentioned = new Set(
      this.db.notifications.filter((n) => n.principal === me && !n.read_at && ["mention", "review"].includes(n.reason)).map((n) => n.item.id),
    );
    for (const i of this.db.items.values()) {
      if (i.archived_at || ["completed", "canceled"].includes(i.state_category)) continue;
      if (i.owner === me && this.state(i)?.needs_human) out.push({ item: i, reason: "review", group: 1 });
      else if (
        i.owner === me &&
        this.db.relations.some(
          (r) =>
            r.type === "blocks" &&
            r.to === i.id &&
            !this.db.items.get(r.from)?.agent &&
            !["completed", "canceled"].includes(this.db.items.get(r.from)?.state_category ?? ""),
        )
      )
        out.push({ item: i, reason: "blocked", group: 2 });
      else if (mentioned.has(i.id)) out.push({ item: i, reason: "mention", group: 3 });
      else if (i.owner === me && !i.agent && i.state_category === "started") out.push({ item: i, reason: "unassigned", group: 4 });
    }
    return out.sort(
      (a, b) =>
        a.group - b.group ||
        (URGENCY[a.item.priority] ?? 9) - (URGENCY[b.item.priority] ?? 9) ||
        (a.item.due ?? "9999").localeCompare(b.item.due ?? "9999") ||
        a.item.updated_at.localeCompare(b.item.updated_at),
    );
  }

  private items(p: Record<string, unknown>) {
    const limit = Math.min(200, Number(p.limit ?? 50));
    const offset = p.cursor ? Number(atob(String(p.cursor))) : 0;
    if (Number.isNaN(offset)) throw invalid("Unknown cursor.");
    let rows: ItemView[];
    let reasons: Map<string, ItemView["decision_reason"]> | null = null;
    const spaces = p.space ? [this.space(p.space).address] : Array.isArray(p.spaces) ? (p.spaces as string[]).map((s) => this.space(s).address) : null;
    if (p.view === "decisions") {
      const d = this.decisions();
      reasons = new Map(d.map((x) => [x.item.id, x.reason]));
      rows = d.map((x) => x.item);
    } else {
      rows = [...this.db.items.values()].filter((i) => p.include_archived || !i.archived_at);
    }
    if (spaces) rows = rows.filter((i) => spaces.includes(i.space));
    const filters: (WireFilter | null)[] = [p.filter as WireFilter | null];
    if (p.view === "my")
      filters.push({
        and: [
          {
            or: [
              { field: "owner", op: "eq", value: "me" },
              { field: "agent", op: "eq", value: "me" },
            ],
          },
          { field: "state_category", op: "nin", value: ["completed", "canceled"] },
        ],
      });
    else if (typeof p.view === "string" && p.view !== "decisions") {
      const v = this.db.views.find((x) => x.id === p.view);
      if (!v) throw notFound();
      filters.push(v.filter);
    }
    rows = rows.filter((i) => filters.every((f) => evalFilter(f, this.ctx(i))));
    if (typeof p.q === "string" && p.q.trim()) {
      const q = p.q.trim();
      const tokens = (q.toLowerCase().match(/[\p{L}\p{N}]{2,}/gu) ?? []).slice(0, 16);
      const score = (i: ItemView): number => {
        if (i.short_id.toLowerCase() === q.toLowerCase()) return 3;
        const words = (s: string) => s.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? [];
        const t = words(i.title);
        const b = words(i.body ?? "");
        const hit = (ws: string[]) => tokens.every((tok) => ws.some((w) => w.startsWith(tok)));
        return hit(t) ? 2 : hit([...t, ...b]) ? 1 : 0;
      };
      const scored = rows.map((i) => [score(i), i] as const).filter(([s]) => s > 0);
      rows = p.sort ? scored.map(([, i]) => i) : scored.sort((a, b) => b[0] - a[0] || b[1].updated_at.localeCompare(a[1].updated_at)).map(([, i]) => i);
    }
    if (!reasons && (!p.q || p.sort)) rows = this.sort(rows, (p.sort as SortKey[] | undefined) ?? [{ field: "updated_at", dir: "desc" }]);
    const page = rows.slice(offset, offset + limit);
    const withBody = Array.isArray(p.fields) && (p.fields as string[]).includes("body");
    const items = page.map((i) => {
      const v = this.view(i, withBody);
      const r = reasons?.get(i.id);
      if (r) v.decision_reason = r;
      return v;
    });
    return {
      items,
      cursor: offset + limit < rows.length ? btoa(String(offset + limit)) : null,
      total: p.count ? (rows.length > 10000 ? null : rows.length) : null,
      principals: this.principalsOf(items.flatMap((i) => [i.owner, i.agent, i.creator, ...(i.members ?? [])])),
    };
  }

  private sort(rows: ItemView[], keys: SortKey[]): ItemView[] {
    const val = (i: ItemView, f: string): unknown => {
      if (f === "priority") return URGENCY[i.priority];
      if (f === "state") {
        const s = this.state(i);
        return s ? ["triage", "backlog", "unstarted", "started", "completed", "canceled"].indexOf(s.category) * 1000 + s.position : null;
      }
      return (i as unknown as Record<string, unknown>)[f] ?? null;
    };
    return [...rows].sort((a, b) => {
      for (const k of keys) {
        const x = val(a, k.field);
        const y = val(b, k.field);
        if (x === y) continue;
        if (x === null) return 1;
        if (y === null) return -1;
        const d = typeof x === "number" && typeof y === "number" ? x - y : String(x).localeCompare(String(y));
        if (d) return k.dir === "asc" ? d : -d;
      }
      return a.id.localeCompare(b.id);
    });
  }

  private get(p: Record<string, unknown>) {
    const item = this.item(p.item);
    const include = (p.include as string[] | undefined) ?? [];
    const out: Record<string, unknown> = { ...this.view(item) };
    const ids: (string | null)[] = [item.owner, item.agent, item.creator, ...(item.members ?? [])];
    if (include.includes("children"))
      out.children = { items: [...this.db.items.values()].filter((c) => c.parent === item.id).map((c) => this.view(c, false)), cursor: null };
    if (include.includes("comments")) {
      const list = this.db.comments.filter((c) => c.item === item.id);
      ids.push(...list.map((c) => c.author));
      out.comments = { records: list, cursor: null };
    }
    if (include.includes("relations"))
      out.relations = {
        records: this.db.relations.filter((r) => r.from === item.id || r.to === item.id).map((r) => this.relationView(r, item.id)),
        cursor: null,
      };
    if (include.includes("links")) out.links = { records: this.db.links.filter((l) => l.item === item.id), cursor: null };
    if (include.includes("updates")) {
      const list = this.db.updates.filter((u) => u.item === item.id).sort((a, b) => b.created_at.localeCompare(a.created_at));
      ids.push(...list.map((u) => u.author));
      out.updates = { records: list, cursor: null };
    }
    if (include.includes("events")) {
      const list = this.db.events.filter((e) => e.item === item.id);
      ids.push(...list.map((e) => e.actor));
      out.events = { events: list, cursor: null };
    }
    out.principals = this.principalsOf(ids);
    return out;
  }

  /** C2.0: who a wake or an ask goes to: `last_agent` when the work was handed back up, else `agent` */
  private target(item: ItemView): PrincipalView | undefined {
    const last = item.last_agent ?? null;
    let id = item.agent ?? last;
    if (item.agent && last && this.ancestorOf(item.agent, last)) id = last;
    return id ? this.db.principals.get(id) : undefined;
  }

  /** whether `a` spawned `b`, directly or further up */
  private ancestorOf(a: string, b: string): boolean {
    for (let p = this.db.parents.get(b); p; p = this.db.parents.get(p)) if (p === a) return true;
    return false;
  }

  private wakeable(p: PrincipalView): WakeState {
    const w = this.wakeOf.get(p.id);
    if (w) return w;
    return p.presence === "online" ? "awake" : p.presence === "offline" ? "unwakeable" : "sleeping";
  }

  private context(p: Record<string, unknown>): ContextView {
    const item = this.item(p.item);
    const nEvents = Math.min(100, Number(p.events ?? 20));
    const target = this.target(item);
    const comments = this.db.comments.filter((c) => c.item === item.id && !c.deleted_at).sort((a, b) => b.created_at.localeCompare(a.created_at));
    const isHuman = (id: string) => this.db.principals.get(id)?.kind === "member";
    const answers = (h: CommentView) => isHuman(h.author) && (h.kind === "comment" || h.kind === "decision" || h.kind === undefined);
    const open = comments.find((c) => c.kind === "question" && !comments.some((h) => answers(h) && h.created_at > c.created_at));
    const status = target ? this.db.agentStatus.get(target.id)?.status : null;
    const st = this.state(item);
    const question: ContextView["question"] = open
      ? { text: open.body, kind: "question", by: open.author, at: open.created_at, comment: open.id }
      : status && (status.state === "blocked" || status.state === "waiting")
        ? { text: status.note, kind: "status", by: target!.id, at: null }
        : st?.needs_human
          ? { text: st.name, kind: "state", by: null, at: null }
          : null;
    const hb = comments.find((c) => c.kind === "handback" || c.kind === "answer");
    const project = this.ancestors(item)
      .map((a) => this.db.items.get(a))
      .find((x) => x?.kind === "project");
    const ups = this.db.updates.filter((u) => u.item === item.id || u.item === project?.id).sort((a, b) => b.created_at.localeCompare(a.created_at));
    const up = ups[0];
    const last_update: ContextView["last_update"] =
      hb && (!up || hb.created_at > up.created_at)
        ? { kind: hb.kind === "answer" ? "answer" : "handback", text: hb.body, by: hb.author, at: hb.created_at }
        : up
          ? { kind: "update", text: up.body, by: up.author, at: up.created_at, health: up.health }
          : null;
    const prs = this.db.links.filter((l) => l.item === item.id && l.kind === "pr").sort((a, b) => b.updated_at.localeCompare(a.updated_at));
    const rel = this.db.relations.filter((r) => r.from === item.id || r.to === item.id);
    const related: ContextView["related"] = [
      ...rel.map((r) => ({ ...this.view(this.db.items.get(r.from === item.id ? r.to : r.from)!, false), relation: this.relationView(r, item.id).relation })),
      ...(item.parent ? [{ ...this.view(this.db.items.get(item.parent)!, false), relation: "parent" }] : []),
      ...[...this.db.items.values()]
        .filter((c) => c.parent === item.id && !["completed", "canceled"].includes(c.state_category))
        .map((c) => ({ ...this.view(c, false), relation: "child" })),
    ].slice(0, Number(p.related ?? 20));
    const activity = this.db.events
      .filter((e) => e.item === item.id)
      .sort((a, b) => b.seq - a.seq)
      .slice(0, nEvents);
    const agent: ContextView["agent"] = target
      ? {
          principal: target,
          presence: target.presence,
          status: this.db.agentStatus.get(target.id)?.status ?? null,
          revivable: target.presence === "hibernated",
          hibernated: target.presence === "hibernated",
          wake: target.presence === "offline" ? null : "claude-bg",
          title: null,
          machine: target.address?.split("/")[1] ?? null,
          wakeable: this.wakeable(target),
        }
      : null;
    const reason = this.decisions().find((d) => d.item.id === item.id)?.reason ?? null;
    const chats = this.db.chats.filter((c) => c.item === item.id && c.state !== "ended").map((c) => this.chatSeen(c) as ChatView);
    return {
      item: this.view(item),
      question,
      last_update,
      prs,
      checks_failing: prs.filter((l) => l.meta.checks === "fail").length,
      review_pending: prs.filter((l) => l.meta.review === "pending").length,
      activity,
      related,
      related_hidden: 0,
      agent,
      reason,
      chats,
      principals: this.principalsOf([
        item.owner,
        item.agent,
        item.last_agent,
        ...comments.map((c) => c.author),
        ...activity.map((e) => e.actor),
        ...related.flatMap((r) => [r.owner, r.agent]),
      ]),
    };
  }

  private woke(item: ItemView, reason: string, outcome: WakeResult["outcome"], target: string | null): void {
    this.emit(
      item.space,
      item,
      "woke",
      { reason: { from: null, to: reason }, target: { from: null, to: target }, outcome: { from: null, to: outcome } },
      `${outcome}: ${reason}`,
    );
  }

  /** C2.4: a wake through the item, explicit or implicit */
  wake(item: ItemView, reason: string, fresh = false): WakeResult {
    const t = this.target(item);
    if (!t && !fresh) throw invalid("The item has no agent to wake.");
    const w = t ? this.wakeable(t) : "unwakeable";
    const implicit = reason !== "explicit";
    let outcome: WakeResult["outcome"];
    if (implicit && w === "unwakeable") {
      outcome = "queued";
      if (item.owner)
        this.db.notifications.push({
          id: this.newId("ntf_"),
          principal: item.owner,
          item: { id: item.id, short_id: item.short_id, title: item.title, space: item.space },
          event: this.newId("evt_"),
          seq: 0,
          reason: "review",
          actor: t?.id ?? this.db.me,
          summary: "needs a fresh lane",
          created_at: this.now(),
          read_at: null,
          snoozed_until: null,
          archived_at: null,
        });
    } else if (fresh || w === "unwakeable") {
      outcome = "fresh";
      setTimeout(() => {
        const handle = `${t?.name ?? "lane"}-2`;
        const p: PrincipalView = { id: this.newId("ep_"), kind: "agent", address: `${this.db.org.handle}/laptop/${handle}`, name: handle, presence: "online" };
        this.db.principals.set(p.id, p);
        this.db.agentStatus.set(p.id, {
          id: p.id,
          harness: this.db.agentStatus.get(t?.id ?? "")?.harness ?? "claude",
          presence: "online",
          status: { state: "working", note: `picking up ${item.short_id}` },
        });
        this.update({ item: item.id, set: { agent: p.id } });
      }, this.options.wakeMs ?? 1500);
    } else if (w === "awake") outcome = "live";
    else if (w === "waking") outcome = "waking";
    else {
      outcome = "waking";
      this.wakeOf.set(t!.id, "waking");
      setTimeout(() => {
        this.wakeOf.delete(t!.id);
        t!.presence = "online";
        const st = this.db.agentStatus.get(t!.id);
        if (st) st.presence = "online";
        this.emit(item.space, item, "updated", null, `${t!.name} is awake`);
      }, this.options.wakeMs ?? 1500);
    }
    this.woke(item, reason, outcome, t?.id ?? null);
    return { outcome, target: t?.id ?? null };
  }

  /** C2.3: the question is a comment of kind ask; the agent's reply comes as a comment of kind answer */
  private ask(item: ItemView, text: string): AskResult {
    if (!text.trim()) throw invalid("Ask something.");
    const t = this.target(item);
    if (!t) throw invalid("The item has no agent.");
    const ask = this.comment(item, this.db.me, text.trim(), "ask", null);
    this.emit(item.space, item, "asked", null, `asked ${t.name}`, { type: "comment", id: ask.id });
    const w = this.wakeable(t);
    if (w === "unwakeable") {
      ask.pending = false;
      ask.error = { code: "not_live", message: `${t.name} cannot be reached; start a fresh lane from this issue.` };
      return { ask, message: this.newId("msg_"), answer: null, pending: false };
    }
    ask.pending = true;
    const delay = (w === "awake" ? 0 : this.wake(item, "ask").outcome === "waking" ? (this.options.wakeMs ?? 1500) : 0) + (this.options.replyMs ?? 900);
    setTimeout(() => {
      ask.pending = false;
      const answer = this.comment(item, t.id, reply(item, t.name, ask.body), "answer", ask.id);
      this.emit(item.space, item, "answered", null, `${t.name} answered`, { type: "comment", id: answer.id }, t.id);
    }, delay);
    return { ask, message: this.newId("msg_"), answer: null, pending: true };
  }

  private comment(item: ItemView, author: string, body: string, kind: NonNullable<CommentView["kind"]>, replyTo: string | null): CommentView {
    const c: CommentView = {
      id: this.newId("cmt_"),
      item: item.id,
      author,
      kind,
      body,
      reply_to: replyTo,
      created_at: this.now(),
      edited_at: null,
      deleted_at: null,
    };
    this.db.comments.push(c);
    return c;
  }

  /** C2.2: a side chat; whole messages, one per turn */
  private chatStart(p: Record<string, unknown>): ChatView {
    const item = this.item(p.item);
    if (this.db.principals.get(this.db.me)?.kind !== "member") throw new Failure(-32003, "scope_refused", "Only people start side chats.");
    const t = this.target(item);
    if (!t) throw invalid("the agent's harness session is not known");
    if (this.db.chats.filter((c) => c.item === item.id && c.state !== "ended").length >= 4)
      throw new Failure(-32005, "too_large", "At most 4 open chats per item.");
    const harness = this.db.agentStatus.get(t.id)?.harness ?? null;
    const id = this.newId("chat_");
    const chat: ChatView = {
      id,
      item: item.id,
      started_by: this.db.me,
      harness,
      mode: harness === "claude" || harness === "grok" ? "fork" : "seeded",
      machine: t.address?.split("/")[1] ?? null,
      endpoint: `${t.address?.split("/").slice(0, 2).join("/")}/chat-${id.slice(-6)}`,
      state: "starting",
      at_seq: this.db.spaces.find((s) => s.address === item.space)!.seq,
      created_at: this.now(),
      ended_at: null,
    };
    this.db.chats.push(chat);
    this.chatMessages.set(id, []);
    this.emit(item.space, item, "chat", { chat: { from: null, to: id }, state: { from: null, to: "starting" } }, "side chat started");
    setTimeout(() => {
      if (chat.state !== "starting") return;
      chat.state = "ready";
      this.chatSay(chat, "chat", `Forked from ${t.name}'s session at ${item.short_id}. I know what it knew up to now; nothing here reaches the live agent.`);
    }, this.options.chatStartMs ?? 300);
    return chat;
  }

  private chatSay(chat: ChatView, from: ChatMessage["from"], text: string): ChatMessage {
    const list = this.chatMessages.get(chat.id)!;
    const m: ChatMessage = { seq: list.length + 1, from, by: from === "human" ? chat.started_by : (chat.endpoint ?? chat.id), text, at: this.now() };
    list.push(m);
    this.publish({ type: "obj_chat", chat: chat.id, message: m });
    return m;
  }

  /** C2.2 and C3: the chat's owner and the space's admins see and drive it */
  private chatMay(c: ChatView): boolean {
    if (c.started_by === this.db.me) return true;
    const space = this.db.spaces.find((s) => s.address === this.db.items.get(c.item)?.space);
    return space?.members?.some((m) => m.principal === this.db.me && m.role === "admin") ?? false;
  }

  private chatOf(id: unknown): ChatView {
    const c = this.db.chats.find((x) => x.id === id);
    if (!c || !this.chatMay(c)) throw notFound();
    return c;
  }

  /** what other members see of a chat: who, when and its state, never its content or endpoint */
  private chatSeen(c: ChatView): ChatView | Pick<ChatView, "id" | "item" | "state" | "started_by" | "created_at" | "ended_at"> {
    return this.chatMay(c) ? c : { id: c.id, item: c.item, state: c.state, started_by: c.started_by, created_at: c.created_at, ended_at: c.ended_at };
  }

  private chatSend(p: Record<string, unknown>): { id: string } {
    const chat = this.chatOf(p.chat);
    if (chat.state === "ended" || chat.state === "failed") throw invalid("The chat has ended.");
    const text = String(p.text ?? "").trim();
    if (!text) throw invalid("Say something.");
    const m = this.chatSay(chat, "human", text);
    const item = this.db.items.get(chat.item)!;
    setTimeout(() => {
      if (chat.state === "ready" || chat.state === "starting") this.chatSay(chat, "chat", reply(item, this.target(item)?.name ?? "agent", text));
    }, this.options.replyMs ?? 900);
    return { id: `${chat.id}:${m.seq}` };
  }

  private chatEnd(p: Record<string, unknown>) {
    const chat = this.chatOf(p.chat);
    chat.state = "ended";
    chat.ended_at = this.now();
    const item = this.db.items.get(chat.item)!;
    const post = p.post as { kind?: "comment" | "decision"; text?: string } | undefined;
    let posted: CommentView | undefined;
    if (post?.text?.trim()) {
      posted = this.comment(item, this.db.me, post.text.trim(), post.kind === "decision" ? "decision" : "comment", null);
      this.emit(item.space, item, "commented", null, post.kind === "decision" ? "decided" : "commented", { type: "comment", id: posted.id });
    }
    this.emit(item.space, item, "chat", { chat: { from: null, to: chat.id }, state: { from: "ready", to: "ended" } }, "side chat ended");
    return { ...chat, ...(posted ? { posted } : {}) };
  }

  private relationView(r: MockRelation, side?: string): RelationView {
    return {
      id: r.id,
      relation: side !== undefined && r.type === "blocks" && r.to === side ? "blocked_by" : r.type,
      from: r.from,
      to: r.to,
      from_short_id: this.db.items.get(r.from)?.short_id ?? "",
      to_short_id: this.db.items.get(r.to)?.short_id ?? "",
      created_by: r.created_by,
      created_at: r.created_at,
    };
  }

  private emit(
    space: string,
    item: ItemView | null,
    type: EventView["type"],
    changes: EventView["changes"],
    summary: string,
    record: EventView["record"] = null,
    actor: string = this.db.me,
  ): EventView {
    const s = this.db.spaces.find((x) => x.address === space)!;
    s.seq++;
    const e: EventView = {
      id: this.newId("evt_"),
      space,
      seq: s.seq,
      at: this.now(),
      actor,
      item: item?.id ?? null,
      type,
      changes,
      record,
      summary,
    };
    this.db.events.push(e);
    this.publish({ type: "obj", at: e.at, space, seq: e.seq, event: e, ...(item ? { item: this.view(item, false) } : {}) });
    return e;
  }

  private create(p: Record<string, unknown>): ItemView {
    const parent = p.parent ? this.item(p.parent) : null;
    const space = parent ? this.space(parent.space) : this.space(p.space);
    const kind = (p.kind as ItemView["kind"]) ?? "issue";
    if (typeof p.title !== "string" || !p.title.trim()) throw invalid("A title is required.");
    const number = Math.max(0, ...[...this.db.items.values()].filter((i) => i.space === space.address).map((i) => i.number)) + 1;
    const now = this.now();
    const stateId = (p.state as string | undefined) ?? "backlog";
    const st = space.states.find((s) => s.id === stateId);
    if (kind === "issue" && !st) throw invalid("Unknown state.");
    const item: ItemView = {
      id: this.newId("obj_"),
      kind,
      space: space.address,
      number,
      short_id: `${space.key}-${number}`,
      address: `${space.address}/${space.key}-${number}`,
      title: p.title.trim(),
      body: (p.body as string | undefined) ?? "",
      ...(kind === "issue" ? { state: stateId } : { status: (p.status as ItemView["status"]) ?? "planned" }),
      state_category: kind === "issue" ? st!.category : "unstarted",
      priority: (p.priority as ItemView["priority"]) ?? 0,
      estimate: (p.estimate as number | null | undefined) ?? null,
      due: (p.due as string | null | undefined) ?? null,
      labels: (p.labels as string[] | undefined) ?? [],
      owner: p.owner === undefined ? (parent?.owner ?? this.db.me) : p.owner === "me" ? this.db.me : (p.owner as string | null),
      agent: (p.agent as string | null | undefined) ?? null,
      parent: parent?.id ?? null,
      cycle: (p.cycle as string | null | undefined) ?? null,
      milestone: (p.milestone as string | null | undefined) ?? null,
      rank: `${number}`.padStart(8, "0"),
      subscribers: 0,
      subscribed: true,
      blocked: false,
      relations_count: 0,
      comments_count: 0,
      links_count: 0,
      creator: this.db.me,
      created_at: now,
      updated_at: now,
      started_at: null,
      completed_at: null,
      canceled_at: null,
      archived_at: null,
      version: 1,
    };
    this.db.items.set(item.id, item);
    this.db.subs.set(item.id, new Set([this.db.me, item.owner, item.agent].filter((x): x is string => !!x)));
    this.emit(space.address, item, "created", null, `created ${item.short_id}`);
    return item;
  }

  private update(p: Record<string, unknown>): ItemView {
    const item = this.item(p.item);
    if (typeof p.if_version === "number" && p.if_version !== item.version) throw new Failure(-32000, "conflict", "The item changed. Reload and try again.");
    const set = (p.set ?? {}) as Record<string, unknown>;
    const changes: Record<string, { from: unknown; to: unknown }> = {};
    const space = this.space(item.space);
    for (const [k, raw] of Object.entries(set)) {
      let v = raw === "me" ? this.db.me : raw;
      if (k === "rank" && v && typeof v === "object") {
        const { before, after } = v as { before?: string; after?: string };
        const b = before ? this.db.items.get(before)?.rank : undefined;
        const a = after ? this.db.items.get(after)?.rank : undefined;
        v = b && a ? `${a}m` : b ? `${b.slice(0, -1)}${String.fromCharCode(b.charCodeAt(b.length - 1) - 1)}z` : a ? `${a}m` : item.rank;
      }
      if (k === "state") {
        const st = space.states.find((s) => s.id === v);
        if (!st) throw invalid("Unknown state.");
        if (st.category !== item.state_category) {
          const now = this.now();
          item.started_at = st.category === "started" ? now : null;
          item.completed_at = st.category === "completed" ? now : null;
          item.canceled_at = st.category === "canceled" ? now : null;
        }
        item.state_category = st.category;
      }
      if (k === "status") {
        item.state_category =
          v === "in_progress" ? "started" : v === "completed" ? "completed" : v === "canceled" ? "canceled" : v === "backlog" ? "backlog" : "unstarted";
      }
      if (k === "archived") {
        item.archived_at = v ? this.now() : null;
        continue;
      }
      const prev = (item as unknown as Record<string, unknown>)[k];
      if (JSON.stringify(prev) === JSON.stringify(v)) continue;
      changes[k] = { from: prev ?? null, to: v ?? null };
      (item as unknown as Record<string, unknown>)[k] = v;
      if ((k === "owner" || k === "agent") && typeof v === "string") this.db.subs.get(item.id)?.add(v);
      if (k === "agent" && typeof prev === "string" && prev !== v) item.last_agent = prev;
    }
    if (Object.keys(changes).length === 0) return item;
    const was = changes.state ? space.states.find((x) => x.id === changes.state!.from) : undefined;
    if (
      item.agent &&
      changes.state &&
      ["unstarted", "started"].includes(item.state_category) &&
      (was?.needs_human || ["completed", "canceled"].includes(was?.category ?? ""))
    )
      queueMicrotask(() => {
        if (this.target(item)) this.wake(item, "sent_back");
      });
    item.version++;
    item.updated_at = this.now();
    const type: EventView["type"] =
      "state" in changes ? "state" : "owner" in changes || "agent" in changes ? "assigned" : "parent" in changes ? "moved" : "updated";
    this.emit(item.space, item, type, changes, `${Object.keys(changes).join(", ")} changed`);
    return item;
  }

  private put(p: Record<string, unknown>): unknown {
    const now = this.now();
    const upsert = <T extends { id: string }>(list: T[], prefix: string, fields: Omit<T, "id">, id?: unknown): T => {
      const existing = typeof id === "string" ? list.find((x) => x.id === id) : undefined;
      if (existing) {
        Object.assign(existing, fields);
        return existing;
      }
      const rec = { ...fields, id: this.newId(prefix) } as T;
      list.push(rec);
      return rec;
    };
    switch (p.type) {
      case "comment": {
        const item = this.item(p.item);
        const c = upsert<CommentView>(
          this.db.comments,
          "cmt_",
          {
            item: item.id,
            author: this.db.me,
            body: String(p.body ?? ""),
            reply_to: (p.reply_to as string | null) ?? null,
            created_at: now,
            edited_at: p.id ? now : null,
            deleted_at: null,
          },
          p.id,
        );
        this.emit(item.space, item, "commented", null, "commented", { type: "comment", id: c.id });
        const agent = this.target(item);
        if (agent && c.body.includes(`@${agent.name}`)) this.wake(item, "comment");
        return c;
      }
      case "relation": {
        const asked = p.relation;
        if (asked !== "blocks" && asked !== "blocked_by" && asked !== "related" && asked !== "duplicate")
          throw invalid("relation is blocks, blocked_by, related or duplicate");
        const first = this.item(p.from ?? p.item);
        const second = this.item(p.to);
        const [from, to] = asked === "blocked_by" ? [second, first] : [first, second];
        const type = asked === "blocked_by" ? "blocks" : asked;
        if (from.id === to.id) throw invalid("An item relates to another item.");
        const dup = this.db.relations.find((r) => r.from === from.id && r.to === to.id && r.type === type);
        if (dup) return this.relationView(dup);
        const r: MockRelation = { id: this.newId("rel_"), type, from: from.id, to: to.id, created_by: this.db.me, created_at: now };
        this.db.relations.push(r);
        if (r.type === "duplicate" && !["completed", "canceled"].includes(from.state_category)) this.update({ item: from.id, set: { state: "canceled" } });
        this.emit(from.space, from, "related", null, `${r.type} ${to.short_id}`, { type: "relation", id: r.id });
        return this.relationView(r);
      }
      case "link": {
        const item = this.item(p.item);
        const existing = this.db.links.find((l) => l.item === item.id && l.url === p.url);
        const l = upsert<LinkView>(
          this.db.links,
          "lnk_",
          {
            item: item.id,
            url: String(p.url),
            kind: (p.kind as LinkView["kind"]) ?? "other",
            title: String(p.title ?? p.url),
            meta: (p.meta as Record<string, unknown>) ?? {},
            created_by: this.db.me,
            created_at: existing?.created_at ?? now,
            updated_at: now,
          },
          existing?.id,
        );
        this.emit(item.space, item, "linked", null, `linked ${l.title}`, { type: "link", id: l.id });
        return l;
      }
      case "update": {
        const item = this.item(p.item);
        const u = upsert<UpdateView>(
          this.db.updates,
          "upd_",
          { item: item.id, health: p.health as UpdateView["health"], body: String(p.body ?? ""), author: this.db.me, created_at: now, edited_at: null },
          p.id,
        );
        item.health = u.health;
        item.health_at = now;
        item.health_stale = false;
        this.emit(item.space, item, "posted", null, `posted ${u.health.replace("_", " ")}`, { type: "update", id: u.id });
        return u;
      }
      case "milestone": {
        const project = this.item(p.project);
        return upsert<MilestoneView>(
          this.db.milestones,
          "ms_",
          {
            project: project.id,
            name: String(p.name),
            target_on: (p.target_on as string | null) ?? null,
            description: String(p.description ?? ""),
            position: Number(p.position ?? this.db.milestones.length),
          },
          p.id,
        );
      }
      case "view": {
        const fields = {
          space: (p.space as string | null) ?? null,
          name: String(p.name ?? "Untitled view"),
          owner: this.db.me,
          shared: !!p.shared,
          layout: (p.layout as ViewView["layout"]) ?? "list",
          filter: (p.filter as WireFilter | null) ?? null,
          sort: (p.sort as SortKey[]) ?? [],
          group: (p.group as ViewView["group"]) ?? "state",
          sub_group: null,
          show_sub_issues: true,
          show_completed: (p.show_completed as ViewView["show_completed"]) ?? "week",
          columns: null,
          position: this.db.views.length,
        };
        return upsert<ViewView>(this.db.views, "viw_", fields, p.id);
      }
      case "state": {
        const space = this.space(p.space);
        const existing = space.states.find((s) => s.id === p.id);
        const fields = {
          name: String(p.name ?? existing?.name ?? "State"),
          category: (p.category as StateView["category"]) ?? existing?.category ?? "unstarted",
          color: String(p.color ?? existing?.color ?? "#8a8a8a"),
          position: Number(p.position ?? existing?.position ?? space.states.length),
          needs_human: Boolean(p.needs_human ?? existing?.needs_human ?? false),
        };
        const st = upsert<StateView>(space.states, "st_", fields, p.id);
        this.emit(space.address, null, "space", null, `state ${st.name} saved`);
        return st;
      }
      case "label": {
        const space = this.space(p.space);
        const existing = space.labels.find((s) => s.id === p.id);
        const name = String(p.name ?? existing?.name ?? "label");
        if (space.labels.some((l) => l.id !== p.id && l.name.toLowerCase() === name.toLowerCase() && !l.archived_at))
          throw invalid("A label with that name exists.");
        const fields = { space: space.address, name, color: String(p.color ?? existing?.color ?? "#8a8a8a"), parent: null, archived_at: null };
        const l = upsert<LabelView>(space.labels, "lbl_", fields, p.id);
        this.emit(space.address, null, "space", null, `label ${l.name} saved`);
        return l;
      }
      default:
        throw invalid(`obj_put type ${String(p.type)} is not in the mock.`);
    }
  }

  private rm(p: Record<string, unknown>): unknown {
    switch (p.type) {
      case "relation": {
        const r = this.db.relations.find((x) => x.id === p.id);
        if (!r) throw notFound();
        this.db.relations = this.db.relations.filter((x) => x.id !== p.id);
        const from = this.db.items.get(r.from)!;
        this.emit(from.space, from, "unrelated", null, `removed ${r.type}`);
        return { removed: true };
      }
      case "view":
        this.db.views = this.db.views.filter((v) => v.id !== p.id);
        return { removed: true };
      case "label":
        for (const s of this.db.spaces) for (const l of s.labels) if (l.id === p.id) l.archived_at = this.now();
        return { removed: true };
      case "comment": {
        const c = this.db.comments.find((x) => x.id === p.id);
        if (!c) throw notFound();
        c.body = "";
        c.deleted_at = this.now();
        return { removed: true };
      }
      default:
        throw invalid(`obj_rm type ${String(p.type)} is not in the mock.`);
    }
  }

  private records(p: Record<string, unknown>) {
    const type = p.type;
    let records: unknown[];
    let ids: string[] = [];
    if (type === "cycle") {
      const space = p.space ? this.space(p.space).address : null;
      records = this.db.cycles
        .filter((c) => !space || c.space === space)
        .map((c) => ({ ...c, rollup: { ...this.rollupOf([...this.db.items.values()].filter((i) => i.cycle === c.id)), history: c.rollup.history ?? [] } }));
    } else if (type === "milestone") {
      const project = this.item(p.item ?? p.project).id;
      records = this.db.milestones
        .filter((m) => m.project === project)
        .map((m) => ({ ...m, rollup: this.rollupOf([...this.db.items.values()].filter((i) => i.milestone === m.id)) }));
    } else if (type === "update") {
      const item = this.item(p.item).id;
      const list = this.db.updates.filter((u) => u.item === item).sort((a, b) => b.created_at.localeCompare(a.created_at));
      ids = list.map((u) => u.author);
      records = list;
    } else if (type === "comment" || type === "link" || type === "relation") {
      const item = this.item(p.item).id;
      if (type === "comment") {
        const list = this.db.comments.filter((c) => c.item === item);
        ids = list.map((c) => c.author);
        records = list;
      } else if (type === "link") records = this.db.links.filter((l) => l.item === item);
      else records = this.db.relations.filter((r) => r.from === item || r.to === item).map((r) => this.relationView(r, item));
    } else if (type === "view") {
      const space = p.space === undefined || p.space === null ? null : this.space(p.space).address;
      records = this.db.views.filter((v) => v.space === space && (space === null ? v.owner === this.db.me : v.shared || v.owner === this.db.me));
    } else if (type === "label") records = p.space ? this.space(p.space).labels : this.db.spaces.flatMap((s) => s.labels);
    else if (type === "state") records = p.space ? this.space(p.space).states : this.db.spaces.flatMap((s) => s.states);
    else throw invalid(`obj_records type ${String(type)} is not in the mock.`);
    return { records, cursor: null, principals: this.principalsOf(ids) };
  }
}

/** the mock agent's voice: short, specific to the item, honest that it is a mock */
function reply(item: ItemView, agent: string, question: string): string {
  const q = question.toLowerCase();
  if (q.includes("why") || q.includes("block"))
    return `I stopped on ${item.short_id} because the next step needs a call I should not make alone. The options are in my last comment; I lean towards the first, since it keeps the suite under 25 minutes and the hosted target is where the risk is.`;
  if (q.includes("test") || q.includes("ci") || q.includes("pass"))
    return `On ${item.short_id}: the unit and conformance runs are green on ts and rust; hosted is the one still pending. I would not merge until it reports.`;
  return `Here is where ${item.short_id} stands: ${item.title.toLowerCase()}. I have the change ready locally and need your decision to continue. Ask me about the trade-offs, the tests, or what happens if we wait. (${agent}, mock reply)`;
}
