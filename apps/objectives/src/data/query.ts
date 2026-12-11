import { evalFilter, URGENCY } from "./filter";
import type { Actor, Category, DecisionReason, Grouping, Id, Issue, Priority, Project, Relation, Workspace, WorkflowState } from "./types";
import type { Capability, SortKey, WireFilter } from "./wire";

const ALL_CAPS: Capability[] = ["objectives.context", "objectives.chat", "objectives.ask", "objectives.wake", "objectives.cycles", "objectives.views"];

export const CATEGORY_ORDER: Category[] = ["triage", "backlog", "unstarted", "started", "completed", "canceled"];
export const OPEN: Category[] = ["triage", "backlog", "unstarted", "started"];
export const PRIORITY_NAMES: Record<Priority, string> = { 0: "No priority", 1: "Urgent", 2: "High", 3: "Medium", 4: "Low" };

export interface Index {
  ws: Workspace;
  live: boolean;
  /** the optional parts the server serves; the pages hide the rest */
  caps: ReadonlySet<Capability>;
  actor: Map<Id, Actor>;
  /** by `space/state`: state ids are per space */
  state: Map<string, WorkflowState>;
  issue: Map<Id, Issue>;
  byKey: Map<string, Issue>;
  children: Map<Id, Issue[]>;
  project: Map<Id, Project>;
  decisions: { issue: Issue; reason: DecisionReason }[];
}

export function index(
  ws: Workspace,
  decisions: { id: Id; reason: DecisionReason }[] = [],
  live = false,
  caps: ReadonlySet<Capability> = new Set(ALL_CAPS),
): Index {
  const children = new Map<Id, Issue[]>();
  const issue = new Map<Id, Issue>();
  const byKey = new Map<string, Issue>();
  for (const i of ws.issues) {
    issue.set(i.id, i);
    byKey.set(i.key.toLowerCase(), i);
    if (i.parentId) {
      const list = children.get(i.parentId);
      if (list) list.push(i);
      else children.set(i.parentId, [i]);
    }
  }
  return {
    ws,
    live,
    caps: new Set(caps),
    actor: new Map(ws.actors.map((a) => [a.id, a])),
    state: new Map(ws.states.map((s) => [`${s.spaceId}/${s.id}`, s])),
    issue,
    byKey,
    children,
    project: new Map(ws.projects.map((p) => [p.id, p])),
    decisions: decisions.flatMap((d) => {
      const i = issue.get(d.id);
      const st = i && ws.states.find((s) => s.spaceId === i.spaceId && s.id === i.stateId);
      if (!i || !st || st.category === "completed" || st.category === "canceled") return [];
      if (d.reason === "review" && !st.needsHuman) return [];
      return [{ issue: i, reason: d.reason }];
    }),
  };
}

export function stateOf(ix: Index, i: Issue): WorkflowState | undefined {
  return ix.state.get(`${i.spaceId}/${i.stateId}`);
}

export function categoryOf(ix: Index, i: Issue): Category {
  return stateOf(ix, i)?.category ?? "backlog";
}

export function isOpen(ix: Index, i: Issue): boolean {
  return OPEN.includes(categoryOf(ix, i));
}

function underProject(ix: Index, projectId: Id | null, id: Id): boolean {
  for (let p = projectId ? ix.project.get(projectId) : undefined; p; p = p.parentId ? ix.project.get(p.parentId) : undefined) if (p.id === id) return true;
  return false;
}

/** the filter evaluated on the client, on the same field names as the wire */
export function matches(ix: Index, i: Issue, f: WireFilter | null): boolean {
  if (!f) return true;
  const space = ix.ws.spaces.find((s) => s.id === i.spaceId);
  return evalFilter(f, {
    me: ix.ws.me,
    today: new Date().toISOString().slice(0, 10),
    get(field) {
      switch (field) {
        case "kind":
          return "issue";
        case "state":
          return i.stateId;
        case "state_category":
          return categoryOf(ix, i);
        case "needs_human":
          return stateOf(ix, i)?.needsHuman ?? false;
        case "owner":
          return i.ownerId;
        case "agent":
          return i.agentId;
        case "labels":
          return i.labelIds;
        case "project":
          return i.projectId;
        case "parent":
          return i.parentId ?? i.projectId;
        case "cycle":
          return i.cycleId;
        case "milestone":
          return i.milestoneId;
        case "space":
          return space?.address ?? null;
        case "updated_at":
          return i.updatedAt;
        case "created_at":
          return i.createdAt;
        case "completed_at":
          return i.completedAt;
        case "external":
          return (i.external ?? []).map((e) => `${e.system}:${e.id}`);
        case "ext_key":
          return (i.external ?? []).find((e) => e.system === "key")?.id ?? null;
        default:
          return (i as unknown as Record<string, unknown>)[field] ?? null;
      }
    },
    under(field, id) {
      if (field === "project") return underProject(ix, i.projectId, id);
      if (field === "parent") return i.parentId === id || underProject(ix, i.projectId, id);
      return i.id === id;
    },
  });
}

export function sorter(ix: Index, keys: SortKey[]): (a: Issue, b: Issue) => number {
  const val = (i: Issue, f: string): string | number | null => {
    switch (f) {
      case "priority":
        return URGENCY[i.priority] ?? 9;
      case "updated_at":
        return i.updatedAt;
      case "created_at":
        return i.createdAt;
      case "due":
        return i.due;
      case "number":
        return i.number;
      case "title":
        return i.title.toLowerCase();
      case "rank":
        return i.rank;
      case "state": {
        const s = stateOf(ix, i);
        return s ? CATEGORY_ORDER.indexOf(s.category) * 1000 + s.position : null;
      }
      default:
        return null;
    }
  };
  return (a, b) => {
    for (const k of keys) {
      const x = val(a, k.field);
      const y = val(b, k.field);
      if (x === y) continue;
      if (x === null) return 1;
      if (y === null) return -1;
      const d = typeof x === "number" && typeof y === "number" ? x - y : String(x).localeCompare(String(y));
      if (d) return k.dir === "asc" ? d : -d;
    }
    return a.id < b.id ? -1 : a.id > b.id ? 1 : 0;
  };
}

export function query(ix: Index, f: WireFilter | null, sort: SortKey[] = [{ field: "priority", dir: "asc" }]): Issue[] {
  return ix.ws.issues.filter((i) => matches(ix, i, f)).sort(sorter(ix, sort));
}

export interface Group {
  key: string;
  label: string;
  /** the value an issue dropped into the group takes, for board moves */
  value: string | number | null;
  issues: Issue[];
}

export function group(ix: Index, issues: Issue[], by: Grouping, spaceId?: Id): Group[] {
  if (by === "none") return [{ key: "all", label: "All issues", value: null, issues }];
  const buckets = new Map<string, Group>();
  const add = (key: string, label: string, value: Group["value"]) => {
    if (!buckets.has(key)) buckets.set(key, { key, label, value, issues: [] });
  };
  if (by === "state") {
    const states = ix.ws.states.filter((s) => s.spaceId === (spaceId ?? ix.ws.spaces[0]?.id));
    states.sort((a, b) => CATEGORY_ORDER.indexOf(a.category) - CATEGORY_ORDER.indexOf(b.category) || a.position - b.position);
    for (const s of states) add(s.id, s.name, s.id);
  }
  if (by === "priority") for (const p of [1, 2, 3, 4, 0] as Priority[]) add(String(p), PRIORITY_NAMES[p], p);
  for (const i of issues) {
    let key: string;
    let label: string;
    let value: Group["value"];
    if (by === "state") {
      key = i.stateId;
      label = stateOf(ix, i)?.name ?? i.stateId;
      value = i.stateId;
    } else if (by === "priority") {
      key = String(i.priority);
      label = PRIORITY_NAMES[i.priority];
      value = i.priority;
    } else if (by === "label") {
      const l = i.labelIds[0] ?? null;
      key = l ?? "none";
      label = l ? (ix.ws.labels.find((x) => x.id === l)?.name ?? "Label") : "No label";
      value = l;
    } else {
      const id = by === "owner" ? i.ownerId : by === "agent" ? i.agentId : by === "project" ? i.projectId : by === "cycle" ? i.cycleId : i.milestoneId;
      key = id ?? "none";
      const none = { owner: "No owner", agent: "No agent", project: "No project", cycle: "No cycle", milestone: "No milestone" }[by];
      label = id
        ? by === "project"
          ? (ix.project.get(id)?.name ?? "Project")
          : by === "cycle"
            ? `Cycle ${ix.ws.cycles.find((c) => c.id === id)?.number ?? ""}`
            : by === "milestone"
              ? (ix.ws.milestones.find((m) => m.id === id)?.name ?? "Milestone")
              : (ix.actor.get(id)?.name ?? "Unknown")
        : none;
      value = id;
    }
    add(key, label, value);
    buckets.get(key)!.issues.push(i);
  }
  const groups = [...buckets.values()];
  if (by !== "state" && by !== "priority") groups.sort((a, b) => (a.value === null ? 1 : b.value === null ? -1 : a.label.localeCompare(b.label)));
  return groups;
}

/** completed scope over open scope, weighted by estimate, as the contract's Rollup */
export function progress(ix: Index, issues: Issue[]): { done: number; total: number; started: number; ratio: number } {
  let done = 0;
  let total = 0;
  let started = 0;
  for (const i of issues) {
    const c = categoryOf(ix, i);
    if (c === "canceled") continue;
    const w = i.estimate ?? 1;
    total += w;
    if (c === "completed") done += w;
    else if (c === "started") started += w;
  }
  return { done, total, started, ratio: total ? done / total : 0 };
}

export function projectIssues(ix: Index, projectId: Id): Issue[] {
  return ix.ws.issues.filter((i) => underProject(ix, i.projectId, projectId));
}

export type RelationKind = "blocks" | "blocked by" | "related" | "duplicate of" | "duplicated by";

export function relationsOf(ix: Index, issueId: Id, relations: Relation[]): { id: Id; kind: RelationKind; issue: Issue }[] {
  const out: { id: Id; kind: RelationKind; issue: Issue }[] = [];
  for (const r of relations) {
    const mine = r.fromId === issueId;
    if (!mine && r.toId !== issueId) continue;
    const other = ix.issue.get(mine ? r.toId : r.fromId);
    if (!other) continue;
    const kind: RelationKind =
      r.type === "blocks" ? (mine ? "blocks" : "blocked by") : r.type === "duplicate" ? (mine ? "duplicate of" : "duplicated by") : "related";
    out.push({ id: r.id, kind, issue: other });
  }
  return out;
}

/** a cheap fuzzy rank: a prefix, then a word start, then a substring, then the letters in order */
export function fuzzy(text: string, q: string): number {
  if (!q) return 1;
  const t = text.toLowerCase();
  const s = q.toLowerCase().trim();
  const at = t.indexOf(s);
  if (at === 0) return 4;
  if (at > 0) return /[\s/:(-]/.test(t[at - 1]!) ? 3 : 2;
  let j = 0;
  for (let i = 0; i < t.length && j < s.length; i++) if (t[i] === s[j]) j++;
  return j === s.length ? 1 : 0;
}
