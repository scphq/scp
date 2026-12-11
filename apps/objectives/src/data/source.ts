import type { Capability } from "./wire";
import type {
  Chat,
  ChatMessage,
  DecisionContext,
  Health,
  Id,
  Issue,
  IssueDetail,
  Label,
  Link,
  Project,
  RelationType,
  View,
  WakeOutcome,
  Workspace,
  WorkflowState,
} from "./types";

export type IssuePatch = Partial<
  Pick<Issue, "title" | "stateId" | "priority" | "estimate" | "due" | "labelIds" | "ownerId" | "agentId" | "parentId" | "projectId" | "milestoneId" | "cycleId">
> & {
  body?: string;
  rank?: { before?: Id; after?: Id };
  /** one label on or off, applied to the labels as stored rather than replacing them */
  labelToggle?: { id: Id; on: boolean };
};

export type Mutation =
  | { op: "issue.create"; spaceId: Id; title: string; set?: IssuePatch }
  | { op: "issue.update"; ids: Id[]; patch: IssuePatch }
  | { op: "issue.subscribe"; id: Id; on: boolean }
  | { op: "comment.create"; issueId: Id; body: string }
  | { op: "relation.create"; fromId: Id; toId: Id; type: RelationType }
  | { op: "relation.delete"; id: Id; issueId: Id }
  | { op: "link.create"; issueId: Id; url: string; title: string; kind: Link["kind"] }
  | { op: "inbox.mark"; ids: Id[] | "all"; read?: boolean; archived?: boolean; snoozeUntil?: string | null }
  | { op: "project.update"; id: Id; patch: Partial<Pick<Project, "name" | "leadId" | "memberIds" | "status" | "targetOn" | "startOn">> }
  | { op: "update.create"; targetId: Id; health: Health; body: string }
  | { op: "view.save"; view: Omit<View, "id" | "ownerId"> & { id?: Id } }
  | { op: "view.delete"; id: Id }
  | { op: "state.save"; spaceId: Id; state: Partial<Omit<WorkflowState, "spaceId">> }
  | { op: "label.save"; spaceId: Id; label: Partial<Omit<Label, "spaceId">> }
  | { op: "agent.wake"; issueId: Id; note?: string; fresh?: boolean }
  | { op: "agent.ask"; issueId: Id; text: string };

/** what a mutation changed, merged into the store by id */
export interface Delta {
  id?: Id;
  wake?: WakeOutcome;
  issues?: Issue[];
  /** archived items, gone from every list */
  removed?: { id: Id; version: number }[];
  /** the whole list of visible spaces: items of a space no longer in it leave */
  spaces?: Workspace["spaces"];
  /** the whole list of saved views the caller sees */
  views?: Workspace["views"];
  workspace?: Partial<
    Pick<Workspace, "projects" | "initiatives" | "milestones" | "updates" | "cycles" | "views" | "states" | "labels" | "notifications" | "unread" | "actors">
  >;
}

/** a change pushed by the server */
export type LiveEvent =
  | { kind: "delta"; delta: Delta; issueId?: Id }
  | { kind: "decisions" }
  | { kind: "status"; open: boolean }
  | { kind: "chat"; chat: Id; message: ChatMessage }
  | { kind: "caps" };

/**
 * where the app reads and writes objectives. `createRpcSource` implements it over the
 * contract's HTTP surface; the transport underneath is the relay or the in-memory mock.
 */
export interface ObjectivesSource {
  load(): Promise<Workspace>;
  detail(issueId: Id): Promise<IssueDetail>;
  decisions(): Promise<{ id: Id; reason: NonNullable<Issue["decisionReason"]> }[]>;
  mutate(m: Mutation): Promise<Delta>;
  /** the optional parts of SPEC 1.2 the server serves, as far as the app knows */
  capabilities(): ReadonlySet<Capability>;
  context(issueId: Id): Promise<DecisionContext>;
  chatStart(issueId: Id): Promise<Chat>;
  chatSend(chatId: Id, text: string): Promise<void>;
  chatMessages(chatId: Id, after?: number): Promise<{ messages: ChatMessage[]; state: Chat["state"] }>;
  chatEnd(chatId: Id, post?: { kind: "comment" | "decision"; text: string }): Promise<Chat>;
  subscribe(listener: (event: LiveEvent) => void): () => void;
}
