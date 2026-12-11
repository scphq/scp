/** the objectives wire shapes, as CONTRACT.md sections 2, 4 and 10 define them (snake_case on the wire) */

export type WakeState = "awake" | "waking" | "sleeping" | "unwakeable";
export type Category = "triage" | "backlog" | "unstarted" | "started" | "completed" | "canceled";
export type WireHealth = "on_track" | "at_risk" | "off_track";
export type ItemKind = "initiative" | "project" | "issue";
export type ItemStatus = "backlog" | "planned" | "in_progress" | "paused" | "completed" | "canceled";

export interface PrincipalView {
  id: string;
  kind: "agent" | "human" | "member" | "system";
  address: string | null;
  name: string;
  presence?: "online" | "idle" | "offline" | "hibernated";
  /** an agent's harness and status line (SPEC 6.1's endpoint fields); optional, proposed as C5 */
  harness?: string | null;
  status?: { state: "working" | "waiting" | "blocked" | "done"; note: string } | null;
}

export type Principals = Record<string, PrincipalView>;

export type CommentKind = "comment" | "question" | "handback" | "ask" | "answer" | "decision";

/** C2.1: the wake target as `obj_context` reports it */
export interface AgentContext {
  principal: PrincipalView;
  presence: PrincipalView["presence"];
  status: { state: "working" | "waiting" | "blocked" | "done"; note: string } | null;
  revivable: boolean;
  hibernated: boolean;
  wake: string | null;
  title: string | null;
  machine: string | null;
  wakeable: WakeState;
}

/** C2.2: a side chat, a fork of the target's session that never touches it */
export interface ChatView {
  id: string;
  item: string;
  started_by: string;
  harness: string | null;
  mode: "fork" | "seeded";
  machine: string | null;
  endpoint: string | null;
  state: "starting" | "ready" | "ended" | "failed";
  reason?: string;
  at_seq: number;
  created_at: string;
  ended_at: string | null;
}

export interface ChatMessage {
  seq: number;
  from: "human" | "chat";
  by: string;
  text: string;
  at: string;
}

/** C2.1: everything a decision needs, from `obj_context {item}` */
export interface ContextView {
  item: ItemView;
  question: { text: string; kind: "question" | "status" | "state"; by: string | null; at: string | null; comment?: string } | null;
  last_update: { kind: "handback" | "update" | "answer"; text: string; by: string; at: string; health?: WireHealth } | null;
  prs: LinkView[];
  checks_failing: number;
  review_pending: number;
  activity: EventView[];
  related: (ItemView & { relation: string })[];
  related_hidden: number;
  agent: AgentContext | null;
  reason: ItemView["decision_reason"] | null;
  chats: ChatView[];
  principals: Principals;
}

/** C2.4 */
export interface WakeResult {
  outcome: "live" | "waking" | "queued" | "fresh" | "throttled";
  target: string | null;
  message?: string;
  to?: string;
}

/** C2.3 */
export interface AskResult {
  ask: CommentView;
  message: string;
  answer: CommentView | null;
  pending: boolean;
}

export interface StateView {
  id: string;
  name: string;
  category: Category;
  color: string;
  position: number;
  needs_human: boolean;
  description?: string;
}

export interface LabelView {
  id: string;
  space: string;
  name: string;
  color: string;
  description?: string;
  parent: string | null;
  archived_at: string | null;
}

export interface Rollup {
  issues: number;
  completed: number;
  started: number;
  canceled: number;
  points: number;
  points_completed: number;
  points_started: number;
  points_canceled: number;
  progress: number;
}

export interface CycleView {
  id: string;
  space: string;
  number: number;
  name: string | null;
  starts_on: string;
  ends_on: string;
  status: "upcoming" | "current" | "past";
  rollup: Rollup & { history?: { date: string; points: number; points_completed: number; points_started: number }[]; scope_added?: number };
  completed_at: string | null;
}

export interface SpaceMember {
  principal: string;
  role: "admin" | "member" | "guest";
  tree: boolean;
  added_by: string;
  added_at: string;
}

export interface SpaceView {
  id: string;
  address: string;
  slug: string;
  key: string;
  name: string;
  description: string;
  access: "private" | "org_read" | "org_write";
  timezone: string;
  role: "admin" | "member" | "guest" | null;
  counts: { items: number; open: number };
  seq: number;
  members?: SpaceMember[];
  states: StateView[];
  labels: LabelView[];
  labels_truncated?: boolean;
  current_cycle: CycleView | null;
  created_at: string;
  archived_at: string | null;
}

export interface ItemView {
  id: string;
  kind: ItemKind;
  space: string;
  number: number;
  short_id: string;
  address: string;
  slug?: string | null;
  title: string;
  body?: string;
  excerpt?: string;
  state?: string;
  status?: ItemStatus;
  state_category: Category;
  priority: 0 | 1 | 2 | 3 | 4;
  estimate?: number | null;
  due?: string | null;
  start_on?: string | null;
  target_on?: string | null;
  labels: string[];
  owner: string | null;
  agent: string | null;
  /** C2.0: the agent that last worked on it, kept after a hand-back or release */
  last_agent?: string | null;
  parent: string | null;
  project?: string | null;
  cycle?: string | null;
  milestone?: string | null;
  members?: string[];
  initiatives?: string[];
  projects?: string[];
  hidden_projects?: number;
  rank: string;
  health?: WireHealth | null;
  health_at?: string | null;
  health_stale?: boolean;
  overdue?: boolean;
  rollup?: Rollup;
  subscribers: number;
  subscribed: boolean;
  blocked: boolean;
  relations_count: number;
  comments_count: number;
  links_count: number;
  /** its entries in external trackers, by system name; `key` is the import key (SPEC 21.12) */
  external?: Record<string, { id: string; url?: string; synced_version?: string; synced_at?: string }>;
  creator: string;
  created_at: string;
  updated_at: string;
  started_at: string | null;
  completed_at: string | null;
  canceled_at: string | null;
  archived_at: string | null;
  version: number;
  decision_reason?: "review" | "blocked" | "mention" | "unassigned";
}

export interface CommentView {
  id: string;
  item: string;
  author: string;
  kind?: CommentKind;
  body: string;
  /** an ask's delivery: still waiting for the agent, or why it could not be delivered */
  pending?: boolean;
  error?: { code: string; message: string };
  reply_to: string | null;
  created_at: string;
  edited_at: string | null;
  deleted_at: string | null;
}

/** `blocked_by` is `blocks` seen from its `to` end; `from` and `to` always keep the stored direction */
export interface RelationView {
  id: string;
  relation: "blocks" | "blocked_by" | "related" | "duplicate";
  from: string;
  to: string;
  from_short_id?: string;
  to_short_id?: string;
  created_by: string;
  created_at: string;
}

export interface LinkView {
  id: string;
  item: string;
  url: string;
  kind: "pr" | "commit" | "release" | "artifact" | "doc" | "attachment" | "other";
  title: string;
  meta: Record<string, unknown>;
  created_by: string;
  created_at: string;
  updated_at: string;
}

export interface MilestoneView {
  id: string;
  project: string;
  name: string;
  target_on: string | null;
  description: string;
  position: number;
  rollup?: Rollup;
}

export interface UpdateView {
  id: string;
  item: string;
  health: WireHealth;
  body: string;
  author: string;
  created_at: string;
  edited_at: string | null;
}

export type Op = "eq" | "neq" | "in" | "nin" | "lt" | "lte" | "gt" | "gte" | "null" | "not_null" | "under" | "has" | "has_any" | "has_all";
export type Cond = { field: string; op: Op; value?: unknown };
export type WireFilter = { and: WireFilter[] } | { or: WireFilter[] } | { not: WireFilter } | Cond;
export interface SortKey {
  field: string;
  dir: "asc" | "desc";
}

export type GroupBy = "state" | "priority" | "owner" | "agent" | "project" | "cycle" | "label" | "milestone" | "none";

export interface ViewView {
  id: string;
  space: string | null;
  name: string;
  owner: string;
  shared: boolean;
  layout: "list" | "board" | "timeline";
  filter: WireFilter | null;
  sort: SortKey[];
  group: GroupBy;
  sub_group: GroupBy | null;
  show_sub_issues: boolean;
  show_completed: "all" | "week" | "none";
  columns: string[] | null;
  position: number;
  archived_at?: string | null;
}

export interface ItemRef {
  id: string;
  short_id: string;
  title: string;
  space: string;
}

export interface NotificationView {
  id: string;
  principal: string;
  item: ItemRef;
  event: string;
  seq: number;
  reason: "assigned" | "owner" | "agent" | "subscribed" | "mention" | "ancestor" | "review" | "due";
  actor: string;
  summary: string;
  created_at: string;
  read_at: string | null;
  snoozed_until: string | null;
  archived_at: string | null;
}

export interface EventView {
  id: string;
  space: string;
  seq: number;
  at: string;
  actor: string;
  item: string | null;
  type:
    | "created"
    | "updated"
    | "state"
    | "assigned"
    | "moved"
    | "archived"
    | "unarchived"
    | "commented"
    | "comment_edited"
    | "comment_deleted"
    | "related"
    | "unrelated"
    | "linked"
    | "unlinked"
    | "posted"
    | "cycle"
    | "space"
    | "asked"
    | "answered"
    | "woke"
    | "chat";
  changes: Record<string, { from: unknown; to: unknown }> | null;
  record: { type: string; id: string } | null;
  summary: string;
}

/** the optional parts of SPEC 1.2 a server may leave out; the app hides what is missing */
export type Capability = "objectives.context" | "objectives.chat" | "objectives.ask" | "objectives.wake" | "objectives.cycles" | "objectives.views";

export interface Bootstrap {
  /** the optional parts this server serves; absent means the app finds out by calling */
  capabilities?: Capability[];
  me: PrincipalView;
  member: { id: string; name: string; role: "owner" | "admin" | "member" };
  spaces: SpaceView[];
  views: ViewView[];
  unread: number;
  limits: Record<string, number>;
}

/** what `/v1/dashboard/events?obj=1` adds to the stream */
export type ObjStreamEvent =
  | { type: "obj"; at: string; space: string; seq: number; event: EventView; item?: ItemView }
  | { type: "obj_inbox"; at: string; unread: number }
  | { type: "obj_chat"; chat: string; message: ChatMessage };

export interface RpcError {
  code: number;
  message: string;
  data?: Record<string, unknown>;
}

export interface Page<T> {
  cursor: string | null;
  principals: Principals;
  items?: T[];
}
