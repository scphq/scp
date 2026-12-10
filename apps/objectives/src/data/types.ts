import type { Category, CycleView, GroupBy, ItemStatus, LinkView, NotificationView, Rollup, SortKey, WireFilter, WireHealth } from "./wire";

/** the app's model: the wire shapes of CONTRACT.md, camel-cased and split by item kind for the pages */

export type Id = string;
export type Presence = "online" | "idle" | "offline" | "hibernated";
export type AgentState = "working" | "waiting" | "blocked" | "done";
export type Health = WireHealth;
export type { Category, ItemStatus, Rollup, WireFilter };

/** a principal: an org member (`mb_`), an endpoint (`ep_`), or the system */
export interface Actor {
  id: Id;
  kind: "human" | "agent" | "system";
  name: string;
  address: string | null;
  presence?: Presence;
  harness?: string | null;
  /** an agent's own status line, joined from the dashboard's endpoint list when the relay serves it */
  status?: { state: AgentState; note: string } | null;
}

export interface Space {
  id: Id;
  address: string;
  key: string;
  name: string;
  slug: string;
  role: "admin" | "member" | "guest" | null;
  local: boolean;
}

export interface WorkflowState {
  id: Id;
  spaceId: Id;
  name: string;
  category: Category;
  color: string;
  position: number;
  needsHuman: boolean;
}

/** 0 none, 1 urgent, 2 high, 3 medium, 4 low, as Linear numbers them */
export type Priority = 0 | 1 | 2 | 3 | 4;

export interface Label {
  id: Id;
  spaceId: Id;
  name: string;
  color: string;
}

export type DecisionReason = "review" | "blocked" | "mention" | "unassigned";

export interface Issue {
  id: Id;
  spaceId: Id;
  number: number;
  key: string;
  address: string;
  title: string;
  body: string | null;
  excerpt: string;
  stateId: Id;
  priority: Priority;
  estimate: number | null;
  due: string | null;
  labelIds: Id[];
  ownerId: Id | null;
  agentId: Id | null;
  /** an issue's parent issue, for sub-issues; its project is `projectId` */
  parentId: Id | null;
  projectId: Id | null;
  milestoneId: Id | null;
  cycleId: Id | null;
  subscribers: number;
  subscribed: boolean;
  /** an open item blocks this one */
  blocked: boolean;
  /** the short ids of the open items blocking it, when known */
  blockedBy?: string[];
  overdue: boolean;
  commentsCount: number;
  linksCount: number;
  relationsCount: number;
  /** its entries in external trackers, sorted by system */
  external?: ExternalRef[];
  rank: string;
  version: number;
  createdAt: string;
  updatedAt: string;
  completedAt: string | null;
  decisionReason?: DecisionReason;
}

export interface ExternalRef {
  system: string;
  id: string;
  url?: string;
}

export interface Project {
  id: Id;
  spaceId: Id;
  key: string;
  parentId: Id | null;
  name: string;
  body: string;
  leadId: Id | null;
  agentId: Id | null;
  memberIds: Id[];
  status: ItemStatus;
  startOn: string | null;
  targetOn: string | null;
  health: Health | null;
  healthStale: boolean;
  initiativeIds: Id[];
  rollup: Rollup | null;
  priority: Priority;
  version: number;
}

export interface Initiative {
  id: Id;
  spaceId: Id;
  key: string;
  name: string;
  body: string;
  ownerId: Id | null;
  agentId: Id | null;
  status: ItemStatus;
  targetOn: string | null;
  health: Health | null;
  projectIds: Id[];
  rollup: Rollup | null;
  version: number;
}

export interface Milestone {
  id: Id;
  projectId: Id;
  name: string;
  targetOn: string | null;
  position: number;
  rollup: Rollup | null;
}

export interface StatusUpdate {
  id: Id;
  targetId: Id;
  authorId: Id;
  health: Health;
  body: string;
  at: string;
}

export interface Cycle {
  id: Id;
  spaceId: Id;
  number: number;
  name: string | null;
  startsOn: string;
  endsOn: string;
  status: CycleView["status"];
  rollup: CycleView["rollup"] | null;
}

export type Grouping = GroupBy;

export interface View {
  id: Id;
  spaceId: Id | null;
  name: string;
  ownerId: Id;
  shared: boolean;
  layout: "list" | "board" | "timeline";
  filter: WireFilter | null;
  group: Grouping;
  sort: SortKey[];
  showCompleted: "all" | "week" | "none";
}

export interface Notification {
  id: Id;
  issueId: Id;
  item: NotificationView["item"];
  actorId: Id;
  reason: NotificationView["reason"];
  summary: string;
  at: string;
  readAt: string | null;
  snoozedUntil: string | null;
  archivedAt: string | null;
}

export interface Comment {
  id: Id;
  issueId: Id;
  authorId: Id;
  kind: "comment" | "question" | "handback" | "ask" | "answer" | "decision";
  pending?: boolean;
  error?: { code: string; message: string };
  body: string;
  replyTo: Id | null;
  createdAt: string;
  editedAt: string | null;
  deleted: boolean;
}

export type RelationType = "blocks" | "related" | "duplicate";

export interface Relation {
  id: Id;
  type: RelationType;
  fromId: Id;
  toId: Id;
}

export interface Link {
  id: Id;
  issueId: Id;
  kind: LinkView["kind"];
  title: string;
  url: string;
  meta: {
    state?: string;
    gate?: string;
    sha?: string;
    number?: number;
    /** C2.0 standard PR meta */
    checks?: "pass" | "fail" | "pending";
    review?: "approved" | "changes_requested" | "pending";
    counts?: { passed: number; failed: number; pending: number };
    size?: number;
    type?: string;
    ref?: string;
  };
  at: string;
}

export interface ActivityEntry {
  id: Id;
  at: string;
  actorId: Id;
  type: string;
  changes: Record<string, { from: unknown; to: unknown }> | null;
  summary: string;
}

export interface Workspace {
  org: { handle: string; name: string };
  me: Id;
  role: "owner" | "admin" | "member";
  actors: Actor[];
  spaces: Space[];
  states: WorkflowState[];
  labels: Label[];
  issues: Issue[];
  projects: Project[];
  milestones: Milestone[];
  updates: StatusUpdate[];
  initiatives: Initiative[];
  cycles: Cycle[];
  views: View[];
  notifications: Notification[];
  unread: number;
}

export interface IssueDetail {
  body: string;
  comments: Comment[];
  activity: ActivityEntry[];
  links: Link[];
  relations: Relation[];
}

export type Wakeable = "awake" | "waking" | "sleeping" | "unwakeable";

/** C2.1: what a human needs to decide, in one read */
export interface DecisionContext {
  question: { text: string; kind: "question" | "status" | "state"; by: Id | null; at: string | null } | null;
  lastUpdate: { kind: "handback" | "update" | "answer"; text: string; by: Id; at: string; health?: Health } | null;
  prs: Link[];
  checksFailing: number;
  reviewPending: number;
  activity: ActivityEntry[];
  related: { issue: Issue; relation: string }[];
  agent: { id: Id; wakeable: Wakeable; presence: Presence | undefined; status: Actor["status"]; machine: string | null; hibernated: boolean } | null;
  reason: DecisionReason | null;
  chats: Chat[];
}

export interface Chat {
  id: Id;
  issueId: Id;
  startedBy: Id;
  harness: string | null;
  mode: "fork" | "seeded";
  machine: string | null;
  endpoint: string | null;
  state: "starting" | "ready" | "ended" | "failed";
  reason?: string;
  createdAt: string;
  endedAt: string | null;
}

export interface ChatMessage {
  seq: number;
  from: "human" | "chat";
  by: string;
  text: string;
  at: string;
}

export type WakeOutcome = "live" | "waking" | "queued" | "fresh" | "throttled";
