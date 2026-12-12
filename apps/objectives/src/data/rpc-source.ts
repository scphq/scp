import type { Delta, IssuePatch, LiveEvent, Mutation, ObjectivesSource } from "./source";
import { type Call, objectivesClient, RpcFailure, type Transport } from "./transport";
import type {
  ActivityEntry,
  Actor,
  Chat,
  ChatMessage,
  Comment,
  DecisionContext,
  Cycle,
  Id,
  Initiative,
  Issue,
  IssueDetail,
  Label,
  Link,
  Milestone,
  Notification,
  Project,
  Relation,
  Space,
  StatusUpdate,
  View,
  Workspace,
  WorkflowState,
} from "./types";
import type {
  AskResult,
  Capability,
  ChatView,
  CommentView,
  ContextView,
  CycleView,
  EventView,
  ItemView,
  LabelView,
  LinkView,
  MilestoneView,
  NotificationView,
  PrincipalView,
  Principals,
  RelationView,
  SpaceView,
  StateView,
  UpdateView,
  ViewView,
  ObjStreamEvent,
  WakeResult,
} from "./wire";

const PAGE = 200;
const EVENT_PAGE = 500;
const POLL_MS = 5000;
const RETRY_MAX_MS = 30_000;
const RESYNC_AFTER = 5;
/** how often an open stream's client checks which spaces it still sees: the stream carries no event for a space the caller lost */
const SPACES_MS = 60_000;

/** the optional parts the app can do without, and the methods that reveal each is missing */
export const OPTIONAL: Capability[] = ["objectives.context", "objectives.chat", "objectives.ask", "objectives.wake", "objectives.cycles", "objectives.views"];
const METHOD_CAP: Record<string, Capability> = {
  obj_context: "objectives.context",
  obj_chat_start: "objectives.chat",
  obj_chat_send: "objectives.chat",
  obj_chat_messages: "objectives.chat",
  obj_chat_end: "objectives.chat",
  obj_chats: "objectives.chat",
  obj_ask: "objectives.ask",
  obj_wake: "objectives.wake",
};

/** an error that says the server does not serve this method at all */
function unserved(e: unknown): boolean {
  if (!(e instanceof RpcFailure)) return false;
  const kind = e.error.data?.code ?? e.error.data?.error;
  return e.error.code === -32601 || kind === "method_not_found";
}
function notFound(e: unknown): boolean {
  return e instanceof RpcFailure && (e.code === "not_found" || e.error.code === -32004);
}
const CATEGORIES = ["triage", "backlog", "unstarted", "started", "completed", "canceled"];

export function actorOf(p: PrincipalView): Actor {
  return {
    id: p.id,
    kind: p.kind === "agent" ? "agent" : p.kind === "system" ? "system" : "human",
    name: p.name,
    address: p.address,
    ...(p.presence ? { presence: p.presence } : {}),
    ...(p.harness !== undefined ? { harness: p.harness } : {}),
    ...(p.status !== undefined ? { status: p.status } : {}),
  };
}

export function spaceOf(s: SpaceView): Space {
  return { id: s.id, address: s.address, key: s.key, name: s.name, slug: s.slug, role: s.role, local: s.address.startsWith("local/") };
}

export function stateOf(spaceId: Id, s: StateView): WorkflowState {
  return { id: s.id, spaceId, name: s.name, category: s.category, color: s.color, position: s.position, needsHuman: s.needs_human };
}

export function labelOf(spaceId: Id, l: LabelView): Label {
  return { id: l.id, spaceId, name: l.name, color: l.color };
}

export function issueOf(i: ItemView, spaceId: Id): Issue {
  return {
    id: i.id,
    spaceId,
    number: i.number,
    key: i.short_id,
    address: i.address,
    title: i.title,
    body: i.body ?? null,
    excerpt: i.excerpt ?? (i.body ?? "").slice(0, 200),
    stateId: i.state ?? "backlog",
    priority: i.priority,
    estimate: i.estimate ?? null,
    due: i.due ?? null,
    labelIds: i.labels,
    ownerId: i.owner,
    agentId: i.agent,
    parentId: i.parent && i.parent !== i.project ? i.parent : null,
    projectId: i.project ?? null,
    milestoneId: i.milestone ?? null,
    cycleId: i.cycle ?? null,
    subscribers: i.subscribers,
    subscribed: i.subscribed,
    blocked: i.blocked,
    overdue: !!i.overdue,
    commentsCount: i.comments_count,
    linksCount: i.links_count,
    relationsCount: i.relations_count,
    external: Object.entries(i.external ?? {}).map(([system, e]) => ({ system, id: e.id, ...(e.url ? { url: e.url } : {}) })),
    rank: i.rank,
    version: i.version,
    createdAt: i.created_at,
    updatedAt: i.updated_at,
    completedAt: i.completed_at ?? i.canceled_at,
    ...(i.decision_reason ? { decisionReason: i.decision_reason } : {}),
  };
}

export function projectOf(i: ItemView, spaceId: Id): Project {
  return {
    id: i.id,
    spaceId,
    key: i.short_id,
    parentId: i.parent,
    name: i.title,
    body: i.body ?? i.excerpt ?? "",
    leadId: i.owner,
    agentId: i.agent,
    memberIds: i.members ?? [],
    status: i.status ?? "planned",
    startOn: i.start_on ?? null,
    targetOn: i.target_on ?? null,
    health: i.health ?? null,
    healthStale: !!i.health_stale,
    initiativeIds: i.initiatives ?? [],
    rollup: i.rollup ?? null,
    priority: i.priority,
    version: i.version,
  };
}

export function initiativeOf(i: ItemView, spaceId: Id): Initiative {
  return {
    id: i.id,
    spaceId,
    key: i.short_id,
    name: i.title,
    body: i.body ?? i.excerpt ?? "",
    ownerId: i.owner,
    agentId: i.agent,
    status: i.status ?? "planned",
    targetOn: i.target_on ?? null,
    health: i.health ?? null,
    projectIds: i.projects ?? [],
    rollup: i.rollup ?? null,
    version: i.version,
  };
}

const cycleOf = (c: CycleView, spaceId: Id): Cycle => ({
  id: c.id,
  spaceId,
  number: c.number,
  name: c.name,
  startsOn: c.starts_on,
  endsOn: c.ends_on,
  status: c.status,
  rollup: c.rollup ?? null,
});
const milestoneOf = (m: MilestoneView): Milestone => ({
  id: m.id,
  projectId: m.project,
  name: m.name,
  targetOn: m.target_on,
  position: m.position,
  rollup: m.rollup ?? null,
});
const updateOf = (u: UpdateView): StatusUpdate => ({ id: u.id, targetId: u.item, authorId: u.author, health: u.health, body: u.body, at: u.created_at });
const viewOf = (v: ViewView, spaceIds: Map<string, Id>): View => ({
  id: v.id,
  spaceId: v.space ? (spaceIds.get(v.space) ?? null) : null,
  name: v.name,
  ownerId: v.owner,
  shared: v.shared,
  layout: v.layout,
  filter: v.filter,
  group: v.group,
  sort: v.sort,
  showCompleted: v.show_completed,
});
const notificationOf = (n: NotificationView): Notification => ({
  id: n.id,
  issueId: n.item.id,
  item: n.item,
  actorId: n.actor,
  reason: n.reason,
  summary: n.summary,
  at: n.created_at,
  readAt: n.read_at,
  snoozedUntil: n.snoozed_until,
  archivedAt: n.archived_at,
});
const commentOf = (c: CommentView): Comment => ({
  id: c.id,
  issueId: c.item,
  authorId: c.author,
  kind: c.kind ?? "comment",
  ...(c.pending !== undefined ? { pending: c.pending } : {}),
  ...(c.error ? { error: c.error } : {}),
  body: c.body,
  replyTo: c.reply_to,
  createdAt: c.created_at,
  editedAt: c.edited_at,
  deleted: !!c.deleted_at,
});
const relationOf = (r: RelationView): Relation => ({ id: r.id, type: r.relation === "blocked_by" ? "blocks" : r.relation, fromId: r.from, toId: r.to });
const linkOf = (l: LinkView): Link => ({ id: l.id, issueId: l.item, kind: l.kind, title: l.title, url: l.url, meta: l.meta as Link["meta"], at: l.updated_at });
const eventOf = (e: EventView): ActivityEntry => ({ id: e.id, at: e.at, actorId: e.actor, type: e.type, changes: e.changes, summary: e.summary });

const chatOf = (c: ChatView): Chat => ({
  id: c.id,
  issueId: c.item,
  startedBy: c.started_by,
  harness: c.harness,
  mode: c.mode,
  machine: c.machine,
  endpoint: c.endpoint,
  state: c.state,
  ...(c.reason ? { reason: c.reason } : {}),
  createdAt: c.created_at,
  endedAt: c.ended_at,
});

/** the wire `set` of an issue patch */
export function wireSet(patch: IssuePatch): Record<string, unknown> {
  const set: Record<string, unknown> = {};
  if (patch.title !== undefined) set.title = patch.title;
  if (patch.body !== undefined) set.body = patch.body;
  if (patch.stateId !== undefined) set.state = patch.stateId;
  if (patch.priority !== undefined) set.priority = patch.priority;
  if (patch.estimate !== undefined) set.estimate = patch.estimate;
  if (patch.due !== undefined) set.due = patch.due;
  if (patch.labelIds !== undefined) set.labels = patch.labelIds;
  if (patch.ownerId !== undefined) set.owner = patch.ownerId;
  if (patch.agentId !== undefined) set.agent = patch.agentId;
  if (patch.parentId !== undefined || patch.projectId !== undefined) set.parent = patch.parentId ?? patch.projectId ?? null;
  if (patch.milestoneId !== undefined) set.milestone = patch.milestoneId;
  if (patch.cycleId !== undefined) set.cycle = patch.cycleId;
  if (patch.rank !== undefined) set.rank = patch.rank;
  return set;
}

/**
 * the app's source over the contract's HTTP surface. It paints from `bootstrap`, pages every
 * item in with `obj_items` (parallel streams per space and category, RPC-batched), and keeps
 * up from the `obj=1` event stream.
 */
export function createRpcSource(t: Transport, opts: { pollMs?: number; spacesMs?: number } = {}): ObjectivesSource & { principals: Map<Id, Actor> } {
  const client = objectivesClient(t);
  const principals = new Map<Id, Actor>();
  const spaceIds = new Map<string, Id>();
  let me = "";
  let batchOps = 100;
  /** the page size every listing asks for: ours, capped by the server's `objPageMax` */
  let pageMax = PAGE;
  let loaded = false;
  let booted: () => void = () => {};
  const bootstrapped = new Promise<void>((r) => {
    booted = r;
  });
  let live: ((e: LiveEvent) => void) | null = null;
  let flushing = false;
  const caps = new Set<Capability>(OPTIONAL);
  const states = new Map<string, StateView>();
  /** each space's last applied event */
  const seqs = new Map<string, number>();
  const known = new Map<Id, { space: string | null; version: number }>();
  const remember = (v: ItemView) => {
    if (v.version >= (known.get(v.id)?.version ?? -1)) known.set(v.id, { space: v.archived_at ? null : v.space, version: v.version });
  };
  /** A missing item has no wire version. Remove through its last known version. */
  const missing = (id: Id) => {
    const item = known.get(id);
    if (item) item.space = null;
    return { id, version: item?.version ?? 0 };
  };
  /** the spaces whose items and records reached the store; one whose snapshot failed is loaded again on the next reconciliation */
  const snapped = new Set<string>();
  /** open side chats this page reads, by their last message seq, for catching up without a stream */
  const chats = new Map<Id, number>();
  const drop = (c: Capability) => {
    if (!caps.delete(c)) return;
    live?.({ kind: "caps" });
  };
  /** an optional method: when the server does not serve it, the capability goes and the error says so */
  async function optional<T>(method: string, params: Record<string, unknown>): Promise<T> {
    try {
      return await client.call<T>(method, params);
    } catch (e) {
      const cap = METHOD_CAP[method];
      if (cap && unserved(e)) drop(cap);
      throw e;
    }
  }

  /** principals arrive with every result; new or changed ones reach the store on the next tick */
  const absorb = (p: Principals | undefined) => {
    let changed = false;
    for (const v of Object.values(p ?? {})) {
      const prev = principals.get(v.id);
      const next = actorOf(v);
      const merged = prev ? { ...prev, ...next } : next;
      if (prev && JSON.stringify(prev) === JSON.stringify(merged)) continue;
      principals.set(v.id, merged);
      changed = true;
    }
    if (changed && live && !flushing) {
      flushing = true;
      queueMicrotask(() => {
        flushing = false;
        live?.({ kind: "delta", delta: { workspace: { actors: [...principals.values()] } } });
      });
    }
  };

  /** follows a list's cursor to its end */
  async function drain<T>(method: string, params: Record<string, unknown>, key: string): Promise<{ list: T[]; last: Record<string, unknown> }> {
    const list: T[] = [];
    let cursor: string | null = null;
    let last: Record<string, unknown> = {};
    do {
      last = await client.call<Record<string, unknown>>(method, { ...params, ...(cursor ? { cursor } : {}) });
      absorb(last.principals as Principals | undefined);
      list.push(...((last[key] as T[] | undefined) ?? []));
      cursor = (last.cursor as string | null | undefined) ?? null;
    } while (cursor);
    return { list, last };
  }
  const sid = (address: string): Id => spaceIds.get(address) ?? address;

  async function pageAll(space: string, category: string): Promise<ItemView[]> {
    const out: ItemView[] = [];
    let cursor: string | null = null;
    do {
      const page: { items: ItemView[]; cursor: string | null; principals: Principals } = await client.call("obj_items", {
        space,
        filter: { field: "state_category", op: "eq", value: category },
        sort: [{ field: "rank", dir: "asc" }],
        limit: pageMax,
        ...(cursor ? { cursor } : {}),
      });
      absorb(page.principals);
      out.push(...page.items);
      cursor = page.cursor;
    } while (cursor);
    return out;
  }

  const split = (items: ItemView[]) => {
    const issues: Issue[] = [];
    const projects: Project[] = [];
    const initiatives: Initiative[] = [];
    for (const i of items) {
      const s = sid(i.space);
      if (i.kind === "issue") issues.push(issueOf(i, s));
      else if (i.kind === "project") projects.push(projectOf(i, s));
      else initiatives.push(initiativeOf(i, s));
    }
    return { issues, projects, initiatives };
  };

  async function fetchItems(ids: Id[]): Promise<ItemView[]> {
    const got = await Promise.all(ids.map((id) => client.call<ItemView & { principals: Principals }>("obj_get", { item: id })));
    for (const g of got) absorb(g.principals);
    return got;
  }

  async function inbox() {
    const { list, last } = await drain<NotificationView>("obj_inbox", { limit: pageMax }, "notifications");
    return { notifications: list.map(notificationOf), unread: Number(last.unread ?? 0) };
  }

  async function records<T>(type: string, extra: Record<string, unknown> = {}): Promise<T[]> {
    return (await drain<T>("obj_records", { type, limit: pageMax, ...extra }, "records")).list;
  }

  /** each space's cycles; a server without cycles loses the capability */
  function cyclesOf(list: SpaceView[]): Promise<Cycle[]> {
    return Promise.all(
      list.map((s) =>
        records<CycleView>("cycle", { space: s.address })
          .catch((e: unknown) => {
            if (!(e instanceof RpcFailure)) throw e;
            if (e.error.code === -32601 || (e.error.code === -32602 && /cycle/i.test(e.error.message))) caps.delete("objectives.cycles");
            return [] as CycleView[];
          })
          .then((cycles) => cycles.map((c) => cycleOf(c, s.id))),
      ),
    ).then((per) => per.flat());
  }

  /** the milestones of projects and the status updates of projects and initiatives */
  async function projectRecords(
    projects: Project[],
    initiatives: Initiative[],
    recovering?: Id,
  ): Promise<{ milestones: Milestone[]; updates: StatusUpdate[] }> {
    const [milestones, updates] = await Promise.all([
      Promise.all(projects.map((p) => records<MilestoneView>("milestone", { project: p.id }))),
      Promise.all(
        [...projects, ...initiatives].map((p) => {
          const read = records<UpdateView>("update", { item: p.id });
          // The same unavailable status history may have blocked the posted event.
          return p.spaceId === recovering ? read.catch(() => []) : read;
        }),
      ),
    ]);
    return { milestones: milestones.flat().map(milestoneOf), updates: updates.flat().map(updateOf) };
  }

  /** fills in who blocks each blocked issue, from its relation records */
  async function withBlockers<T extends { issues?: Issue[] }>(d: T): Promise<T> {
    const blocked = (d.issues ?? []).filter((i) => i.blocked);
    if (!blocked.length) return d;
    const pages = await Promise.all(blocked.map((i) => records<RelationView>("relation", { item: i.id }))).catch(() => null);
    if (!pages) return d;
    const by = new Map(blocked.map((i, k) => [i.id, pages[k]!.filter((r) => r.relation === "blocked_by").map((r) => r.from_short_id ?? r.from)]));
    return { ...d, issues: d.issues!.map((i) => (by.has(i.id) ? { ...i, blockedBy: by.get(i.id)! } : i)) };
  }

  /** every live label of the spaces, paging those whose view was truncated */
  async function labelsOf(list: SpaceView[]): Promise<Label[]> {
    const per = await Promise.all(
      list.map(async (s) =>
        (s.labels_truncated ? await records<LabelView>("label", { space: s.address }) : s.labels).filter((l) => !l.archived_at).map((l) => labelOf(s.id, l)),
      ),
    );
    return per.flat();
  }

  async function spaces(): Promise<{ states: WorkflowState[]; labels: Label[] }> {
    const r = await client.call<{ spaces: SpaceView[]; principals: Principals }>("obj_spaces");
    absorb(r.principals);
    return { states: r.spaces.flatMap((s) => s.states.map((x) => stateOf(s.id, x))), labels: await labelsOf(r.spaces) };
  }

  /** the caller's cross-space views and every view of each space it sees: its own and the shared ones */
  async function viewsOf(list: SpaceView[], crossSpace?: ViewView[]): Promise<View[]> {
    const quiet = (p: Promise<ViewView[]>) =>
      p.catch((e: unknown) => {
        if (e instanceof RpcFailure) return [] as ViewView[];
        throw e;
      });
    const per = await Promise.all([
      crossSpace ? Promise.resolve(crossSpace) : quiet(records<ViewView>("view", { space: null, limit: pageMax })),
      ...list.map((s) => quiet(records<ViewView>("view", { space: s.address, limit: pageMax }))),
    ]);
    const byId = new Map<Id, View>();
    for (const v of per.flat()) if (!v.archived_at) byId.set(v.id, viewOf(v, spaceIds));
    return [...byId.values()];
  }

  let reconciling: Promise<unknown> = Promise.resolve();
  /** one reconciliation at a time, so an older read never answers after a newer one */
  function reconcile(force: boolean, resync?: string): Promise<Delta | null> {
    const run = reconciling.then(() => reconcileNow(force, resync));
    reconciling = run.catch(() => {});
    return run;
  }

  /**
   * brings the visible spaces up to date: spaces the caller gained have their items paged in and
   * their events followed, spaces it lost leave. A resync replaces one space's snapshot and cursor.
   */
  async function reconcileNow(force: boolean, resync?: string): Promise<Delta | null> {
    if (!loaded) return null;
    const r = await client.call<{ spaces: SpaceView[]; principals: Principals }>("obj_spaces");
    absorb(r.principals);
    const fresh = r.spaces.filter((s) => s.address === resync || !snapped.has(s.address));
    const gone = [...new Set([...seqs.keys(), ...snapped])].filter((a) => !r.spaces.some((s) => s.address === a));
    if (!force && !fresh.length && !gone.length) return null;
    for (const a of gone) {
      seqs.delete(a);
      snapped.delete(a);
    }
    for (const s of r.spaces) {
      spaceIds.set(s.address, s.id);
      for (const st of s.states) states.set(`${s.address}/${st.id}`, st);
    }
    for (const s of fresh) if (!seqs.has(s.address)) seqs.set(s.address, s.seq);
    // Keep writes that arrive while the replacement snapshot is paging.
    const recovering = fresh.find((s) => s.address === resync);
    const previous = new Map<Id, number>();
    if (recovering) {
      for (const [id, item] of known) if (item.space === recovering.address) previous.set(id, item.version);
    }
    const pages = await Promise.all(fresh.flatMap((s) => CATEGORIES.map((c) => pageAll(s.address, c))));
    const items = pages.flat();
    const parts = split(items);
    const [{ issues }, cycles, { milestones, updates }] = await Promise.all([
      withBlockers({ issues: parts.issues }),
      cyclesOf(fresh),
      projectRecords(parts.projects, parts.initiatives, recovering?.id),
    ]);
    const [views, labels] = [await viewsOf(r.spaces), await labelsOf(r.spaces)];
    for (const s of fresh) snapped.add(s.address);
    for (const item of items) {
      remember(item);
      if (item.space === resync) previous.delete(item.id);
    }
    const removed = [];
    if (recovering) {
      for (const [id, version] of previous) {
        const current = known.get(id);
        if (current?.space === recovering.address && current.version === version) removed.push(missing(id));
      }
      seqs.set(recovering.address, recovering.seq);
    }
    return {
      issues,
      ...(removed.length ? { removed } : {}),
      spaces: r.spaces.map(spaceOf),
      views,
      workspace: {
        projects: parts.projects,
        initiatives: parts.initiatives,
        cycles,
        milestones,
        updates,
        states: r.spaces.flatMap((s) => s.states.map((x) => stateOf(s.id, x))),
        labels,
      },
    };
  }

  /** adds or takes off one label against the item as stored, retrying when another write lands in between */
  async function toggleLabel(item: Id, set: Record<string, unknown>, t: { id: Id; on: boolean }): Promise<ItemView> {
    for (let tries = 1; ; tries++) {
      const cur = await client.call<ItemView & { principals: Principals }>("obj_get", { item });
      absorb(cur.principals);
      const labels = t.on ? [...new Set([...cur.labels, t.id])] : cur.labels.filter((x) => x !== t.id);
      if (labels.length === cur.labels.length && !Object.keys(set).length) return cur;
      try {
        return await client.call<ItemView>("obj_update", { item, set: { ...set, labels }, if_version: cur.version });
      } catch (e) {
        if (tries >= 5 || !(e instanceof RpcFailure && e.code === "conflict")) throw e;
      }
    }
  }

  /** a chat's messages after `after`, page by page while the server's `next` advances */
  async function readChat(chat: Id, after: number): Promise<{ messages: ChatMessage[]; next: number; state: Chat["state"] }> {
    const seen = new Map<number, ChatMessage>();
    let at = after;
    for (;;) {
      const r = await optional<{ messages: ChatMessage[]; next?: number; state: Chat["state"] }>("obj_chat_messages", { chat, after: at });
      for (const m of r.messages) seen.set(m.seq, m);
      const next = typeof r.next === "number" ? r.next : (r.messages.at(-1)?.seq ?? at);
      if (!r.messages.length || next <= at) return { messages: [...seen.values()].sort((a, b) => a.seq - b.seq), next: Math.max(at, next), state: r.state };
      at = next;
    }
  }

  /** an item view as a store delta: archived items leave the lists */
  const itemDelta = (views: ItemView[]): Delta => {
    const d: Delta = { issues: [], workspace: { projects: [], initiatives: [] }, removed: [] };
    for (const v of views) {
      remember(v);
      if (v.archived_at) {
        d.removed!.push({ id: v.id, version: v.version });
        continue;
      }
      const s = sid(v.space);
      if (v.kind === "issue") d.issues!.push(issueOf(v, s));
      else if (v.kind === "project") d.workspace!.projects!.push(projectOf(v, s));
      else d.workspace!.initiatives!.push(initiativeOf(v, s));
    }
    return d;
  };

  async function views(m: Extract<Mutation, { op: "view.save" | "view.delete" }>): Promise<Delta> {
    if (m.op === "view.save") {
      const v = m.view;
      const space = v.spaceId ? [...spaceIds.entries()].find(([, id]) => id === v.spaceId)?.[0] : null;
      const r = await client.call<ViewView>("obj_put", {
        type: "view",
        ...(v.id ? { id: v.id } : {}),
        space,
        name: v.name,
        shared: v.shared,
        layout: v.layout,
        filter: v.filter,
        group: v.group,
        sort: v.sort,
        show_completed: v.showCompleted,
      });
      return { id: r.id, workspace: { views: [viewOf(r, spaceIds)] } };
    }
    await client.rm("view", m.id);
    return {};
  }

  /** what a decision needs, from the core methods alone, for a server without `obj_context` */
  async function fallbackContext(issueId: Id): Promise<DecisionContext> {
    const d = await source.detail(issueId);
    const r = await client.call<ItemView & { principals: Principals }>("obj_get", { item: issueId });
    absorb(r.principals);
    const comments = [...d.comments].filter((c) => !c.deleted).sort((a, b) => b.createdAt.localeCompare(a.createdAt));
    const human = (id: Id) => principals.get(id)?.kind === "human";
    const workers = new Set([r.agent, r.last_agent].filter((x): x is string => !!x));
    const open = comments.find(
      (c) =>
        c.kind === "question" &&
        workers.has(c.authorId) &&
        !comments.some((h) => human(h.authorId) && (h.kind === "comment" || h.kind === "decision") && h.createdAt > c.createdAt),
    );
    const hb = comments.find((c) => c.kind === "handback" || c.kind === "answer");
    const targetId = !r.last_agent || !r.agent || r.agent === r.last_agent ? (r.agent ?? r.last_agent ?? null) : null;
    const target = targetId ? principals.get(targetId) : undefined;
    const st = r.state ? states.get(`${r.space}/${r.state}`) : undefined;
    const question: DecisionContext["question"] = open
      ? { text: open.body, kind: "question", by: open.authorId, at: open.createdAt }
      : target?.status && (target.status.state === "blocked" || target.status.state === "waiting")
        ? { text: target.status.note, kind: "status", by: target.id, at: null }
        : st?.needs_human
          ? { text: st.name, kind: "state", by: null, at: null }
          : null;
    const related = await Promise.all(
      d.relations.slice(0, 20).map(async (x) => {
        const other = x.fromId === issueId ? x.toId : x.fromId;
        const [v] = await fetchItems([other]).catch(() => [] as ItemView[]);
        return v ? { issue: issueOf(v, sid(v.space)), relation: x.type === "blocks" && x.toId === issueId ? "blocked_by" : x.type } : null;
      }),
    );
    return {
      question,
      lastUpdate: hb ? { kind: hb.kind === "answer" ? "answer" : "handback", text: hb.body, by: hb.authorId, at: hb.createdAt } : null,
      prs: d.links.filter((l) => l.kind === "pr"),
      checksFailing: d.links.filter((l) => l.kind === "pr" && l.meta.checks === "fail").length,
      reviewPending: d.links.filter((l) => l.kind === "pr" && l.meta.review === "pending").length,
      activity: [...d.activity].reverse().slice(0, 20),
      related: related.filter((x): x is { issue: Issue; relation: string } => !!x),
      agent: target
        ? {
            id: target.id,
            wakeable: target.presence === "online" ? "awake" : "sleeping",
            presence: target.presence,
            status: target.status ?? null,
            machine: target.address?.split("/")[1] ?? null,
            hibernated: target.presence === "hibernated",
          }
        : null,
      reason: r.decision_reason ?? null,
      chats: [],
    };
  }

  const source: ObjectivesSource & { principals: Map<Id, Actor> } = {
    principals,
    async load(): Promise<Workspace> {
      const boot = await t.bootstrap();
      me = boot.me.id;
      if (Array.isArray(boot.capabilities)) {
        const before = [...caps].sort().join();
        caps.clear();
        for (const c of OPTIONAL) if (boot.capabilities.includes(c)) caps.add(c);
        if ([...caps].sort().join() !== before) live?.({ kind: "caps" });
      }
      for (const sp of boot.spaces) {
        for (const st of sp.states) states.set(`${sp.address}/${st.id}`, st);
        if (!seqs.has(sp.address)) seqs.set(sp.address, sp.seq);
      }
      batchOps = boot.limits.objBatchOps ?? 100;
      pageMax = Math.max(1, Math.min(PAGE, boot.limits.objPageMax ?? PAGE));
      booted();
      loaded = true;
      absorb({ [boot.me.id]: boot.me });
      for (const s of boot.spaces) spaceIds.set(s.address, s.id);
      const streams = boot.spaces.flatMap((s) => CATEGORIES.map((c) => pageAll(s.address, c)));
      const [pages, cycles, box] = await Promise.all([Promise.all(streams), cyclesOf(boot.spaces), inbox()]);
      for (const sp of boot.spaces) snapped.add(sp.address);
      const items = pages.flat();
      for (const item of items) remember(item);
      const parts = split(items);
      const { projects, initiatives } = parts;
      const { issues } = await withBlockers({ issues: parts.issues });
      const { milestones, updates } = await projectRecords(projects, initiatives);
      return {
        org: { handle: boot.spaces[0]?.address.split("/")[0] ?? "local", name: boot.spaces[0]?.address.split("/")[0] ?? "local" },
        me,
        role: boot.member.role,
        actors: [...principals.values()],
        spaces: boot.spaces.map(spaceOf),
        states: boot.spaces.flatMap((s) => s.states.map((x) => stateOf(s.id, x))),
        labels: await labelsOf(boot.spaces),
        issues,
        projects,
        initiatives,
        milestones,
        updates,
        cycles,
        views: await viewsOf(boot.spaces, boot.views),
        notifications: box.notifications,
        unread: box.unread,
      };
    },

    async detail(issueId: Id): Promise<IssueDetail> {
      type Page<T> = { records: T[]; cursor: string | null };
      const r = await client.call<
        ItemView & {
          principals: Principals;
          comments: Page<CommentView>;
          relations: Page<RelationView>;
          links: Page<LinkView>;
          events: { events: EventView[]; cursor: string | null };
        }
      >("obj_get", { item: issueId, include: ["comments", "relations", "links", "events"] });
      absorb(r.principals);
      const rest = async <T>(page: Page<T>, type: string): Promise<T[]> =>
        page.cursor
          ? [...page.records, ...(await drain<T>("obj_records", { type, item: issueId, cursor: page.cursor, limit: pageMax }, "records")).list]
          : page.records;
      const events = async (): Promise<EventView[]> => {
        const out = [...r.events.events];
        if (!r.events.cursor) return out;
        for (;;) {
          const after = out.at(-1)?.seq ?? 0;
          const more = await client.call<{ events: EventView[]; principals: Principals }>("obj_events", { space: r.space, item: issueId, after, limit: 500 });
          absorb(more.principals);
          out.push(...more.events);
          if (more.events.length < 500) return out;
        }
      };
      const [comments, relations, links, activity] = await Promise.all([
        rest(r.comments, "comment"),
        rest(r.relations, "relation"),
        rest(r.links, "link"),
        events(),
      ]);
      return {
        body: r.body ?? "",
        comments: comments.map(commentOf),
        relations: relations.map(relationOf),
        links: links.map(linkOf),
        activity: activity.map(eventOf),
      };
    },

    capabilities: () => caps,

    async context(issueId: Id): Promise<DecisionContext> {
      if (!caps.has("objectives.context")) return fallbackContext(issueId);
      let c: ContextView;
      try {
        c = await optional<ContextView>("obj_context", { item: issueId });
      } catch (e) {
        if (unserved(e)) return fallbackContext(issueId);
        throw e;
      }
      absorb(c.principals);
      absorb(
        c.agent
          ? { [c.agent.principal.id]: { ...c.agent.principal, ...(c.agent.presence ? { presence: c.agent.presence } : {}), status: c.agent.status } }
          : {},
      );
      return {
        question: c.question ? { text: c.question.text, kind: c.question.kind, by: c.question.by, at: c.question.at } : null,
        lastUpdate: c.last_update
          ? {
              kind: c.last_update.kind,
              text: c.last_update.text,
              by: c.last_update.by,
              at: c.last_update.at,
              ...(c.last_update.health ? { health: c.last_update.health } : {}),
            }
          : null,
        prs: c.prs.map(linkOf),
        checksFailing: c.checks_failing,
        reviewPending: c.review_pending,
        activity: c.activity.map(eventOf),
        related: c.related.map((r) => ({ issue: issueOf(r, sid(r.space)), relation: r.relation })),
        agent: c.agent
          ? {
              id: c.agent.principal.id,
              wakeable: c.agent.wakeable,
              presence: c.agent.presence,
              status: c.agent.status,
              machine: c.agent.machine,
              hibernated: c.agent.hibernated,
            }
          : null,
        reason: c.reason ?? null,
        chats: c.chats.map(chatOf),
      };
    },

    async chatStart(issueId: Id): Promise<Chat> {
      const started = chatOf(await optional<ChatView>("obj_chat_start", { item: issueId }));
      if (!chats.has(started.id)) chats.set(started.id, 0);
      return started;
    },

    async chatSend(chatId: Id, text: string): Promise<void> {
      await optional("obj_chat_send", { chat: chatId, text });
    },

    async chatMessages(chatId: Id, after = 0) {
      const r = await readChat(chatId, after);
      if (r.state === "ended" || r.state === "failed") chats.delete(chatId);
      else if (r.next >= (chats.get(chatId) ?? 0)) chats.set(chatId, r.next);
      return { messages: r.messages, state: r.state };
    },

    async chatEnd(chatId: Id, post?: { kind: "comment" | "decision"; text: string }): Promise<Chat> {
      const ended = chatOf(await optional<ChatView>("obj_chat_end", { chat: chatId, ...(post ? { post } : {}) }));
      chats.delete(chatId);
      return ended;
    },

    async decisions() {
      await bootstrapped;
      const { list } = await drain<ItemView>("obj_items", { view: "decisions", limit: pageMax }, "items");
      return list.map((i) => ({ id: i.id, reason: i.decision_reason ?? "review" }));
    },

    async mutate(m: Mutation): Promise<Delta> {
      const issueDelta = itemDelta;
      switch (m.op) {
        case "issue.create": {
          const space = [...spaceIds.entries()].find(([, id]) => id === m.spaceId)?.[0];
          const v = await client.call<ItemView>("obj_create", { space, kind: "issue", title: m.title, ...wireSet(m.set ?? {}) });
          return { id: v.id, ...issueDelta([v]) };
        }
        case "issue.update": {
          const set = wireSet(m.patch);
          const toggle = m.patch.labelToggle;
          if (toggle) return issueDelta(await Promise.all(m.ids.map((id) => toggleLabel(id, set, toggle))));
          if (m.ids.length === 1) return issueDelta([await client.call<ItemView>("obj_update", { item: m.ids[0], set })]);
          const chunks: Id[][] = [];
          for (let k = 0; k < m.ids.length; k += batchOps) chunks.push(m.ids.slice(k, k + batchOps));
          const done = await Promise.all(chunks.map((ids) => client.batch(ids.map((item) => ({ method: "obj_update", params: { item, set } })))));
          return issueDelta(done.flatMap((r) => r.results as ItemView[]));
        }
        case "issue.subscribe":
          await client.subscribe({ item: m.id }, m.on);
          return issueDelta(await fetchItems([m.id]));
        case "comment.create":
          await client.comment(m.issueId, m.body);
          return issueDelta(await fetchItems([m.issueId]));
        case "relation.create":
          await client.relate(m.fromId, m.type, m.toId);
          return withBlockers(issueDelta(await fetchItems([m.fromId, m.toId])));
        case "relation.delete":
          await client.rm("relation", m.id);
          return withBlockers(issueDelta(await fetchItems([m.issueId])));
        case "link.create":
          await client.put("link", { item: m.issueId, url: m.url, title: m.title, kind: m.kind });
          return issueDelta(await fetchItems([m.issueId]));
        case "inbox.mark": {
          await client.inboxMark({
            ...(m.ids === "all" ? { all: true } : { ids: m.ids }),
            ...(m.read !== undefined ? { read: m.read } : {}),
            ...(m.archived !== undefined ? { archived: m.archived } : {}),
            ...(m.snoozeUntil !== undefined ? { snooze_until: m.snoozeUntil } : {}),
          });
          const box = await inbox();
          return { workspace: box };
        }
        case "project.update": {
          const set: Record<string, unknown> = {};
          const p = m.patch;
          if (p.name !== undefined) set.title = p.name;
          if (p.leadId !== undefined) set.owner = p.leadId;
          if (p.memberIds !== undefined) set.members = p.memberIds;
          if (p.status !== undefined) set.status = p.status;
          if (p.targetOn !== undefined) set.target_on = p.targetOn;
          if (p.startOn !== undefined) set.start_on = p.startOn;
          const v = await client.call<ItemView>("obj_update", { item: m.id, set });
          remember(v);
          return { workspace: { projects: [projectOf(v, sid(v.space))] } };
        }
        case "update.create": {
          const u = await client.call<UpdateView>("obj_put", { type: "update", item: m.targetId, health: m.health, body: m.body });
          const [v] = await fetchItems([m.targetId]);
          remember(v!);
          const s = sid(v!.space);
          return {
            workspace: { updates: [updateOf(u)], ...(v!.kind === "project" ? { projects: [projectOf(v!, s)] } : { initiatives: [initiativeOf(v!, s)] }) },
          };
        }
        case "view.save":
        case "view.delete":
          try {
            return await views(m);
          } catch (e) {
            if (e instanceof RpcFailure && (e.error.code === -32601 || (e.error.code === -32602 && /view/i.test(e.error.message)))) drop("objectives.views");
            throw e;
          }
        case "state.save": {
          const space = [...spaceIds.entries()].find(([, id]) => id === m.spaceId)?.[0];
          const s = m.state;
          await client.put("state", {
            space,
            ...(s.id ? { id: s.id } : {}),
            ...(s.name !== undefined ? { name: s.name } : {}),
            ...(s.category !== undefined ? { category: s.category } : {}),
            ...(s.color !== undefined ? { color: s.color } : {}),
            ...(s.position !== undefined ? { position: s.position } : {}),
            ...(s.needsHuman !== undefined ? { needs_human: s.needsHuman } : {}),
          });
          return { workspace: await spaces() };
        }
        case "agent.wake": {
          const r = await optional<WakeResult>("obj_wake", { item: m.issueId, ...(m.note ? { note: m.note } : {}), ...(m.fresh ? { fresh: true } : {}) });
          return { wake: r.outcome };
        }
        case "agent.ask": {
          const r = await optional<AskResult>("obj_ask", { item: m.issueId, text: m.text });
          if (!r.pending && !r.answer && r.ask.error) throw new Error(r.ask.error.message);
          return {};
        }
        case "label.save": {
          const space = [...spaceIds.entries()].find(([, id]) => id === m.spaceId)?.[0];
          const l = m.label;
          await client.put("label", {
            space,
            ...(l.id ? { id: l.id } : {}),
            ...(l.name !== undefined ? { name: l.name } : {}),
            ...(l.color !== undefined ? { color: l.color } : {}),
          });
          return { workspace: await spaces() };
        }
      }
    },

    subscribe(listener: (e: LiveEvent) => void): () => void {
      live = listener;
      let decisionTimer: ReturnType<typeof setTimeout> | undefined;
      let poll: ReturnType<typeof setInterval> | undefined;
      let revalidate: ReturnType<typeof setInterval> | undefined;
      let opened = false;
      let polling = false;
      let stopped = false;
      type Frame = Extract<ObjStreamEvent, { type: "obj" }>;
      /** One writer per space. A reconnect requests a read even if a frame is already in flight. */
      type Work = {
        through: number;
        frames: Map<number, Frame>;
        catchUp: boolean;
        failures: number;
        running: boolean;
        timer?: ReturnType<typeof setTimeout>;
      };
      const pending = new Map<string, Work>();
      const frame = async (e: Frame, work: Work) => {
        const id = e.item?.id ?? e.event.item;
        if (id) {
          const views = e.item
            ? [e.item]
            : await fetchItems([id]).catch((err: unknown) => {
                if (!notFound(err)) throw err;
                return [];
              });
          const delta = views.length ? await withBlockers(itemDelta(views)) : null;
          if (stopped || !seqs.has(e.space)) return;
          if (delta) listener({ kind: "delta", delta, issueId: id });
          else listener({ kind: "delta", delta: { removed: [missing(id)] } });
          if (views.length && e.event.type === "posted") {
            const updates = await records<UpdateView>("update", { item: id });
            if (!stopped && seqs.has(e.space)) listener({ kind: "delta", delta: { workspace: { updates: updates.map(updateOf) } } });
          }
        }
        if (e.event.type === "space") {
          const d = await reconcile(true);
          if (!stopped && d) listener({ kind: "delta", delta: d });
        }
        if (stopped || seqs.get(e.space) !== e.seq - 1) return;
        seqs.set(e.space, e.seq);
        work.failures = 0;
        clearTimeout(decisionTimer);
        decisionTimer = setTimeout(() => listener({ kind: "decisions" }), 300);
      };
      const replay = async (space: string, after: number, work: Work) => {
        let r: { events: EventView[]; principals: Principals };
        try {
          r = await client.call("obj_events", { space, after, limit: EVENT_PAGE });
        } catch (e) {
          if (!notFound(e)) throw e;
          const d = await reconcile(false);
          if (!stopped && d) listener({ kind: "delta", delta: d });
          return;
        }
        absorb(r.principals);
        if (opened) {
          work.through = Math.max(work.through, r.events.at(-1)?.seq ?? 0);
          if (r.events.length === EVENT_PAGE) work.catchUp = true;
        }
        for (const event of r.events) {
          if (stopped || seqs.get(space) !== event.seq - 1) return;
          await frame({ type: "obj", at: event.at, space, seq: event.seq, event }, work);
        }
      };
      const run = async (space: string, work: Work) => {
        work.running = true;
        while (!stopped) {
          const after = seqs.get(space);
          if (after === undefined || (!work.catchUp && after >= work.through)) break;
          try {
            if (work.failures >= RESYNC_AFTER) {
              const d = await reconcile(false, space);
              if (!stopped && d) listener({ kind: "delta", delta: d });
              work.failures = 0;
              continue;
            }
            const next = work.frames.get(after + 1);
            if (next) {
              work.frames.delete(next.seq);
              await frame(next, work);
            } else {
              work.catchUp = false;
              await replay(space, after, work);
            }
            if (seqs.get(space) !== after || after >= work.through || work.frames.has(after + 1)) continue;
          } catch {
            // A failed read and an empty page before a known frame both leave a gap.
          }
          if (stopped || !seqs.has(space)) break;
          work.frames.clear();
          work.catchUp = true;
          if (++work.failures === RESYNC_AFTER) continue;
          work.running = false;
          if (poll) return;
          const delay = Math.min((opts.pollMs ?? POLL_MS) * 2 ** (work.failures - 1), RETRY_MAX_MS);
          work.timer = setTimeout(() => {
            delete work.timer;
            void run(space, work);
          }, delay);
          return;
        }
        pending.delete(space);
      };
      const follow = (space: string, e?: Frame) => {
        if (stopped) return;
        if (e && !seqs.has(space)) seqs.set(space, e.seq - 1);
        if (e && e.seq <= seqs.get(space)!) return;
        const work: Work = pending.get(space) ?? { through: 0, frames: new Map(), catchUp: false, failures: 0, running: false };
        if (e) {
          work.through = Math.max(work.through, e.seq);
          if (!work.timer && work.frames.size < EVENT_PAGE) work.frames.set(e.seq, e);
        } else work.catchUp = true;
        if (work.running || work.timer) return;
        pending.set(space, work);
        return run(space, work);
      };
      /** without a stream (a bearer, or none offered), catch up with the spec'd `obj_events` instead */
      const tick = async () => {
        if (polling) return;
        polling = true;
        try {
          const changed = await reconcile(false);
          if (changed) listener({ kind: "delta", delta: changed });
          await Promise.all([...seqs.keys()].map((space) => follow(space)));
          const box = await inbox();
          listener({ kind: "delta", delta: { workspace: box } });
          for (const [chat, after] of chats) {
            const r = await readChat(chat, after);
            for (const m of r.messages) listener({ kind: "chat", chat, message: m });
            if (r.state === "ended" || r.state === "failed") chats.delete(chat);
            else if (r.next > (chats.get(chat) ?? 0)) chats.set(chat, r.next);
          }
        } catch {
        } finally {
          polling = false;
        }
      };
      const off = t.events(async (e) => {
        if (stopped) return;
        if (e.type === "open") {
          const catchUp = opened || poll ? [...seqs.keys()] : [...pending.keys()];
          opened = true;
          clearInterval(poll);
          poll = undefined;
          clearInterval(revalidate);
          revalidate = setInterval(() => {
            reconcile(false).then(
              (d) => d && listener({ kind: "delta", delta: d }),
              () => {},
            );
          }, opts.spacesMs ?? SPACES_MS);
          listener({ kind: "status", open: true });
          await Promise.all(catchUp.map((space) => follow(space)));
          return;
        }
        if (e.type === "closed") {
          clearInterval(revalidate);
          revalidate = undefined;
          listener({ kind: "status", open: false });
          if (!opened && !poll) poll = setInterval(() => void tick(), opts.pollMs ?? POLL_MS);
          return;
        }
        if (e.type === "obj") await follow(e.space, e);
        if (e.type === "obj_chat") listener({ kind: "chat", chat: e.chat, message: e.message });
        if (e.type === "obj_inbox") listener({ kind: "delta", delta: { workspace: await inbox() } });
      });
      return () => {
        stopped = true;
        live = null;
        for (const work of pending.values()) clearTimeout(work.timer);
        pending.clear();
        clearTimeout(decisionTimer);
        clearInterval(poll);
        clearInterval(revalidate);
        off();
      };
    },
  };
  return source;
}

export type { Call };
