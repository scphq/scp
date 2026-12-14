export type ObjKind = "initiative" | "project" | "issue"
export type ObjCategory = "triage" | "backlog" | "unstarted" | "started" | "completed" | "canceled"
export type ObjStatus = "backlog" | "planned" | "in_progress" | "paused" | "completed" | "canceled"
export type ObjRole = "admin" | "member" | "guest"
export type ObjAccess = "private" | "org_read" | "org_write"
export type ObjHealth = "on_track" | "at_risk" | "off_track"
export type ObjRecordType = "state" | "label" | "cycle" | "milestone" | "view" | "template" | "comment" | "relation" | "link" | "update"
export type ObjRelationType = "blocks" | "related" | "duplicate"
export type ObjLinkKind = "pr" | "commit" | "release" | "artifact" | "doc" | "attachment" | "other"
export type ObjReason = "assigned" | "owner" | "agent" | "subscribed" | "mention" | "ancestor" | "review" | "due"
export type ObjEventType =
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
  | "chat"
  | "external"

export interface ObjPrincipalView {
  id: string
  kind: "agent" | "human" | "member" | "system"
  address: string | null
  name: string
  presence?: "online" | "idle" | "offline" | "hibernated"
  /** agents: the harness and the status note (SPEC 6.1, 11.1) */
  harness?: string | null
  status?: { state: string; note: string } | null
}

export type ObjPrincipals = Record<string, ObjPrincipalView>

export interface ObjState {
  id: string
  name: string
  category: ObjCategory
  color: string
  position: number
  needs_human: boolean
  description?: string
  /** in views: its entries in external systems (SPEC 21.12) */
  external?: ObjExternalMap
}

/** an item's or record's entry in one external system (SPEC 21.12) */
export interface ObjExternal {
  id: string
  url?: string
  synced_version?: string
  synced_at?: string
}

/** entries by system name; `key` is the item's `ext_key` */
export type ObjExternalMap = Record<string, ObjExternal>

/** which side owns a field of a mirrored item */
export type ObjMirrorOwner = "scp" | "external"

/** a space's mirror of one external system (SPEC 21.12) */
export interface ObjMirrorSettings {
  enabled: boolean
  direction: "in" | "out" | "both"
  owns?: Record<string, ObjMirrorOwner>
}

export interface ObjCycleSettings {
  weeks: number
  starts_on: string
  upcoming: number
  rollover: boolean
}

export type ObjReviewPolicy = { mode: "none" } | { mode: "required"; reviewer: "orchestrator" | "human" | "either"; default_reviewer?: string }

export interface ObjReview {
  id: string
  item: string
  requested_by: string
  reviewer: string
  version: number
  material: string
  generation: number
  request_seq: number
  requested_at: string
  request_note: string | null
  state: "requested" | "approved" | "changes_requested" | "dismissed"
  decided_at: string | null
  decision: "approved" | "changes_requested" | null
  comment: string | null
  dismissed_at: string | null
  dismissal: "replaced" | "material_changed" | "policy_changed" | "ineligible" | "canceled" | "space_archived" | null
  used_version: number | null
}

export interface ObjReviewSummary {
  mode: ObjReviewPolicy["mode"]
  material: string
  latest: Pick<ObjReview, "id" | "reviewer" | "requested_by" | "version" | "material" | "state" | "used_version"> | null
}

export interface ObjSpaceSettings {
  review?: ObjReviewPolicy
  agents_edit: "own" | "all"
  notify_ancestors: boolean
  update_stale_days: number
  default_state: string
  triage_state: string
  repo: string | null
  fleet: boolean
  chat_retention_days: number
  /** where the fleet reads a space's pull requests: `gh` with each person's own gh, or null for nowhere */
  pr_source: "gh" | null
  /** the space's mirrors, by system name (SPEC 21.12) */
  mirrors: Record<string, ObjMirrorSettings>
}

export interface ObjMember {
  principal: string
  role: ObjRole
  tree: boolean
  added_by: string
  added_at: string
}

export interface ObjRollup {
  issues: number
  completed: number
  started: number
  canceled: number
  points: number
  points_completed: number
  points_started: number
  points_canceled: number
  progress: number
}

export interface ObjLabel {
  id: string
  space: string
  name: string
  color: string
  description?: string
  parent: string | null
  created_by: string
  created_at: string
  updated_at: string
  archived_at: string | null
  external?: ObjExternalMap
}

export interface ObjCycleView {
  id: string
  space: string
  number: number
  name: string | null
  starts_on: string
  ends_on: string
  status: "upcoming" | "current" | "past"
  rollup: ObjRollup & { scope_added: number; history: { date: string; points: number; points_completed: number; points_started: number }[] }
  completed_at: string | null
  created_by: string
  created_at: string
  updated_at: string
  archived_at: string | null
  external?: ObjExternalMap
}

export interface ObjSpaceView {
  id: string
  address: string
  slug: string
  key: string
  name: string
  description: string
  access: ObjAccess
  timezone: string
  cycles: ObjCycleSettings | null
  settings: ObjSpaceSettings
  members?: ObjMember[]
  role: ObjRole | null
  counts: { items: number; open: number }
  seq: number
  states: ObjState[]
  labels: ObjLabel[]
  labels_truncated?: true
  current_cycle: ObjCycleView | null
  created_at: string
  created_by: string
  archived_at: string | null
}

export interface ObjItemView {
  id: string
  kind: ObjKind
  space: string
  number: number
  short_id: string
  address: string
  slug: string | null
  title: string
  body?: string
  excerpt?: string
  state: string | null
  status: ObjStatus | null
  state_category: ObjCategory
  priority: number
  estimate: number | null
  due: string | null
  start_on: string | null
  target_on: string | null
  labels: string[]
  owner: string | null
  agent: string | null
  parent: string | null
  project: string | null
  cycle: string | null
  milestone: string | null
  members?: string[]
  initiatives?: string[]
  projects?: string[]
  hidden_projects?: number
  projects_truncated?: true
  rank: string
  ext_key: string | null
  external: ObjExternalMap
  last_agent: string | null
  health: ObjHealth | null
  health_at: string | null
  health_stale: boolean
  overdue: boolean
  rollup: ObjRollup | null
  subscribers: number
  subscribed: boolean
  blocked: boolean
  relations_count: number
  comments_count: number
  links_count: number
  creator: string
  created_at: string
  updated_at: string
  started_at: string | null
  completed_at: string | null
  canceled_at: string | null
  archived_at: string | null
  version: number
  review?: ObjReviewSummary
  decision_reason?: "peer_review" | "review" | "blocked" | "mention" | "unassigned"
}

export interface ObjEvent {
  id: string
  space: string
  seq: number
  at: string
  actor: string
  item: string | null
  type: ObjEventType
  changes: Record<string, { from: unknown; to: unknown }> | null
  record: { type: ObjRecordType | "member" | "space"; id: string } | null
  summary: string
}

export interface ObjNotification {
  id: string
  principal: string
  item: { id: string; short_id: string; address: string; title: string }
  event: string
  seq: number
  reason: ObjReason
  actor: string
  summary: string
  created_at: string
  read_at: string | null
  snoozed_until: string | null
  archived_at: string | null
}

export type ObjOp = "eq" | "neq" | "in" | "nin" | "lt" | "lte" | "gt" | "gte" | "null" | "not_null" | "under" | "has" | "has_any" | "has_all"

export type ObjFilter = { and: ObjFilter[] } | { or: ObjFilter[] } | { not: ObjFilter } | ObjCond

export interface ObjCond {
  field: string
  op: ObjOp
  value?: unknown
}

export interface ObjSort {
  field: string
  dir: "asc" | "desc"
}

/** who calls an objectives method: a principal, with the home's steward right and, for an endpoint, the id messages are sent from */
export interface ObjCaller {
  principal: string
  kind: "agent" | "human" | "member"
  steward: boolean
  /** an unscoped observer or a scoped dashboard session: reads only */
  readOnly?: boolean
}

export const OBJ_LIMITS = {
  objSpacesMax: 256,
  objItemsMax: 1_000_000,
  objDepthMax: 16,
  objBatchOps: 100,
  objFilterNodes: 64,
  objPageMax: 200,
  objInboxMax: 10_000,
  objMembersMax: 1000,
  objLabelsMax: 1000,
  objRelationsMax: 256,
  objLinksMax: 256,
  objViewsMax: 500,
} as const

export type ObjLimits = { -readonly [K in keyof typeof OBJ_LIMITS]: number }
