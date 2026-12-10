import type { AgentStatus, MockDb } from "./mock-server";
import type { Category, CommentView, CycleView, ItemView, LabelView, PrincipalView, SpaceView, StateView, WireHealth } from "./wire";

const DAY = 86_400_000;

export const DEFAULT_STATES: [string, string, Category, boolean, string][] = [
  ["triage", "Triage", "triage", true, "#c4570c"],
  ["backlog", "Backlog", "backlog", false, "#9a9a9a"],
  ["todo", "Todo", "unstarted", false, "#6b6b6b"],
  ["in_progress", "In Progress", "started", false, "#b07800"],
  ["in_review", "In Review", "started", true, "#4746d4"],
  ["blocked", "Blocked", "started", true, "#c2341f"],
  ["done", "Done", "completed", false, "#18794e"],
  ["canceled", "Canceled", "canceled", false, "#9a9a9a"],
];

const MEMBERS: string[] = ["Maintainer", "Reviewer", "Operator", "Designer", "Release desk"];

const AGENTS: [string, string, string, AgentStatus["presence"], AgentStatus["status"]][] = [
  ["orchestrator", "claude", "laptop", "online", { state: "working", note: "dispatching objectives lanes" }],
  ["obj-core", "claude", "laptop", "online", { state: "working", note: "objectives storage on the hub" }],
  ["obj-ui", "claude", "laptop", "online", { state: "working", note: "design system and mock pages" }],
  ["obj-fleet", "codex", "laptop", "idle", { state: "waiting", note: "building swarm obj against the contract" }],
  ["sol-review", "codex", "vm-eu-2", "online", { state: "working", note: "reviewing #358 follow-ups" }],
  ["ci-flakes", "claude", "vm-eu-1", "hibernated", { state: "done", note: "quarantined two flaky waker tests" }],
  ["conformance", "opencode", "vm-eu-3", "online", { state: "blocked", note: "needs a decision on hosted compat mode" }],
  ["relay-perf", "muse", "studio", "idle", { state: "waiting", note: "bench done, waiting on bench box access" }],
  ["mesh-dns", "pi", "node1", "offline", null],
  ["docs-writer", "gemini", "laptop", "idle", { state: "working", note: "drafting the topics guide" }],
];

const LABELS: [string, string][] = [
  ["bug", "#d1453b"],
  ["feature", "#4746d4"],
  ["perf", "#c27c0e"],
  ["spec", "#0f8a6c"],
  ["conformance", "#7a56c9"],
  ["ui", "#c03d86"],
  ["security", "#b4321f"],
  ["docs", "#5f6b7a"],
  ["fleet", "#1a73e8"],
  ["good first issue", "#3f7d20"],
];

const SPACES: [string, string, string][] = [
  ["SCP", "scp", "SCP"],
  ["HUB", "hub", "Hosted relay"],
  ["WEB", "web", "scp.dev"],
];

/** space, title, body, status, lead, agent, start, target, parent, initiatives */
const PROJECTS: [number, string, string, ItemView["status"], number | null, number | null, number, number, number | null][] = [
  [0, "Objectives", "A Linear-grade tracker built into SCP, for humans and agents together.", "in_progress", 0, 0, -14, 30, null],
  [0, "Objectives: core", "Storage, the API and the topic fan-out behind objectives.", "in_progress", 0, 1, -7, 18, 0],
  [0, "Objectives: UI", "The app: list, board, timeline, project pages and the decision queue.", "in_progress", 0, 2, -7, 21, 0],
  [0, "Objectives: fleet", "Lanes, hand-backs and the ledger import write objectives on their own.", "planned", 2, 3, 3, 35, 0],
  [0, "Pub/sub topics", "SPEC 1.1 section 20 topics, shipped in #358.", "completed", 1, null, -45, -3, null],
  [1, "Relay workerd perf", "Hold p95 below 40 ms on the hosted relay under fleet load.", "in_progress", 2, 7, -20, 10, null],
  [1, "Multi-machine conformance", "Rust and mixed meshes pass the same suite as one machine.", "in_progress", 1, 6, -12, 14, null],
  [2, "Docs refresh", "Topics, objectives and the CLI reference on scp.dev.", "planned", 3, 9, 5, 40, null],
];

/** title, space, priority, state, owner, agent, labels, project, estimate, due (days), parent issue */
type Seed = [string, number, ItemView["priority"], string, number | null, number | null, number[], number | null, number | null, number | null, number | null];

const ISSUES: Seed[] = [
  ["Objectives data model and storage on the hub", 0, 1, "in_progress", 0, 1, [1, 3], 1, 8, 4, null],
  ["Write CONTRACT.md for the objectives API", 0, 1, "done", 0, 1, [3], 0, 3, -1, null],
  ["Design system: tokens, type scale, icons", 0, 2, "in_progress", 3, 2, [5], 2, 5, 2, null],
  ["Command palette with C to create and fuzzy jump", 0, 2, "in_progress", 0, 2, [5, 1], 2, 3, null, 2],
  ["Quick pickers for status, priority, owner, agent, labels and due date", 0, 2, "todo", 0, 2, [5], 2, 3, null, 2],
  ["Virtualised issue list that stays smooth at 10k rows", 0, 2, "todo", 0, 2, [2, 5], 2, 5, null, null],
  ["Board view with drag between states", 0, 3, "todo", 3, 2, [5], 2, 3, null, null],
  ["Decision queue: items blocked on a human come first", 0, 1, "todo", 0, 2, [5, 8], 2, 2, 3, null],
  ["Pick the hosted compat mode for conformance runs", 0, 1, "blocked", 0, 6, [4], 6, null, 0, null],
  ["Lane spawn creates a child project with the brief as body", 0, 2, "backlog", 0, 3, [8], 3, 5, null, null],
  ["Hand-back posts a status update and moves the state", 0, 2, "backlog", 0, 3, [8], 3, 3, null, null],
  ["Import FEATURE-LEDGER.md into objectives once", 0, 3, "backlog", 4, null, [8], 3, 2, null, null],
  ["Fan out item updates to the owner, the agent and subscribers", 0, 2, "todo", 0, 1, [1, 3], 1, 5, null, null],
  ["Claims by endpoint id survive renames and restarts", 0, 2, "in_review", 0, 1, [3], 1, 2, 1, null],
  ["Topic subscribe leaks a waiter after unsubscribe", 0, 1, "done", 1, 5, [0], 4, 1, null, null],
  ["SPEC 1.1 section 20: topics on the wire", 0, 2, "done", 0, 4, [3], 4, 5, null, null],
  ["Flaky waker test on ts-native under parallel runs", 0, 2, "done", 2, 5, [0, 4], null, null, null, null],
  ["relay_objectives MCP tool", 0, 3, "backlog", 0, null, [1], 1, 3, null, null],
  ["swarm obj list, show, claim and move", 0, 3, "in_progress", 0, 3, [1], 3, 5, null, null],
  ["Peer-review gate before Done", 0, 4, "backlog", 0, null, [1], null, null, null, null],
  ["Address parsing accepts uppercase org handles", 0, 0, "triage", null, null, [0], null, null, null, null],
  ["Short ids collide when two spaces share a key", 0, 0, "triage", null, null, [0, 3], null, null, null, null],
  ["Local-only spaces on an unlinked broker", 0, 3, "backlog", 0, null, [1], 1, 3, null, null],
  ["Templates for issues and projects", 0, 4, "backlog", null, null, [1], null, null, null, null],
  ["Cancel the old graph tab redirect", 0, 4, "canceled", 2, null, [], null, null, null, null],
  ["p95 regression after DO hibernation change", 1, 1, "blocked", 2, 7, [2, 0], 5, 5, -1, null],
  ["Batch D1 writes in the session sweep", 1, 3, "in_review", 2, 7, [2], 5, 2, null, null],
  ["Cache org membership in the hub object", 1, 2, "todo", 2, 7, [2], 5, 3, null, null],
  ["Mixed mesh: rust broker drops topic acks", 1, 1, "in_progress", 1, 6, [0, 4], 6, 3, 2, null],
  ["Run multi-machine conformance in CI nightly", 1, 3, "todo", 2, 8, [4], 6, 2, null, null],
  ["Turnstile challenge on device sign-in", 1, 3, "done", 2, 4, [6], null, null, null, null],
  ["Rotate the dashboard CSRF secret per deploy", 1, 2, "backlog", 1, null, [6], null, null, null, null],
  ["Objectives routes on the hosted relay", 1, 2, "backlog", 0, 2, [1], 2, 3, null, null],
  ["Topics guide", 2, 3, "in_progress", 3, 9, [7], 7, 2, null, null],
  ["Objectives overview page", 2, 3, "backlog", 3, 9, [7], 7, 3, null, null],
  ["CLI reference for swarm obj", 2, 4, "backlog", 3, null, [7], 7, 2, null, null],
  ["OG image shows the wrong harness row", 2, 3, "triage", null, null, [0, 5], null, null, null, null],
  ["Mermaid diagrams flash unstyled in dark mode", 2, 4, "todo", 3, null, [0, 5], null, 1, null, null],
  ["Review the objectives mock UI", 0, 1, "in_review", 0, 2, [5], 2, 1, 1, 2],
  ["Started without an agent: wire the dashboard events channel", 0, 2, "in_progress", 0, null, [1], 2, 2, null, null],
];

/** project, author (member), health, body, days ago */
const UPDATES: [number, number, WireHealth, string, number][] = [
  [0, 0, "on_track", "Contract approved. UI started against a mock so pages land before the core.", -0.5],
  [0, 0, "on_track", "Brief approved. Three lanes dispatched: core, UI and fleet.", -6],
  [2, 3, "at_risk", "Design system is in. Board drag and the 10k-row list are the risk: both need the store settled first.", -1],
  [1, 0, "on_track", "Contract approved. Storage schema next, then the conformance suite.", -0.4],
  [5, 2, "off_track", "p95 is at 58 ms after the hibernation change. Bench box access is the blocker.", -1],
  [6, 1, "at_risk", "Rust broker drops topic acks on mixed meshes. Fix in progress.", -2],
  [4, 0, "on_track", "Shipped in #358. Closing out.", -3],
];

/** name, body, owner, status, projects, target */
const INITIATIVES: [string, string, number, ItemView["status"], number[], number][] = [
  ["Fleet x SCP", "The fleet's ledger and roster live in SCP as objectives, written by the agents themselves.", 0, "in_progress", [0, 1, 2, 3, 4], 45],
  ["Hosted relay at fleet scale", "The hosted relay carries a full fleet: p95 under 40 ms, multi-machine meshes conformant.", 2, "in_progress", [5, 6], 30],
  ["Docs that teach the protocol", "Every shipped feature has a guide and a reference page on scp.dev.", 3, "planned", [7], 60],
];

/** issue, author (`m` member or `a` agent with index), body, days ago */
const COMMENTS: [number, string, string, number][] = [
  [1, "a1", "First draft is up. The open question is whether a decision is a field on the item or comes from the state.", -1.2],
  [1, "m0", "From the state. In Review, Blocked and Triage carry `needs_human`; the decision queue reads that.", -1.1],
  [1, "a2", "Works for the queue. I will sort by owner first, then the reason, then priority.", -1],
  [8, "a6", "Hosted compat needs SCP_CONFORMANCE_COMPAT=1 on the hosted target only, or on every engine? The suite takes 22 minutes either way.", -0.3],
  [0, "a1", "Schema is in. Initiatives, projects and issues share one items table; relations are one edge table.", -0.6],
  [25, "a7", "Bench numbers attached. p95 went from 31 ms to 58 ms after the hibernation change.", -0.8],
  [25, "a7", "Can I get access to the staging bench box? I need it to confirm the fix before I mark this done.", -0.5],
  [25, "m2", "I will get you on the bench box today.", -0.2],
  [
    13,
    "a1",
    "Hand-back: claims are keyed by endpoint id now, with a migration for existing rows. Conformance is green on ts, rust and hosted. Ready for review.",
    -0.9,
  ],
  [38, "a2", "Screenshots of every page in both themes are attached. Board, list and the decision queue are ready for a look.", -0.1],
];

const VERBS = ["Fix", "Add", "Refactor", "Measure", "Document", "Harden", "Remove", "Speed up", "Test", "Split"];
const NOUNS = [
  "the broker queue",
  "topic fan-out",
  "the waker",
  "device login",
  "the hub sweep",
  "session revive",
  "endpoint claims",
  "relay RPC",
  "the graph tab",
  "peek levels",
  "the mesh resolver",
  "native changesets",
  "the CLI inbox",
  "spawn holds",
  "MCP tools",
];
const TAILS = [
  "on rust-turso",
  "under load",
  "for hosted orgs",
  "on ts-node",
  "in the dashboard",
  "after restart",
  "with wakers on",
  "for local spaces",
  "",
  "",
];

function rng(seed: number): () => number {
  let a = seed >>> 0;
  return () => {
    a = (a + 0x6d2b79f5) >>> 0;
    let t = a;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
}

export function seed(now: number, extra: number): MockDb {
  const rand = rng(7);
  const pick = <T>(xs: readonly T[]): T => xs[Math.floor(rand() * xs.length)]!;
  let n = 0;
  const id = (prefix: string) => `${prefix}${now.toString(36).padStart(9, "0")}${(++n).toString(16).padStart(16, "0")}`;
  const iso = (days: number) => new Date(now + days * DAY).toISOString();
  const day = (days: number) => iso(days).slice(0, 10);
  const org = { handle: "acme", name: "Acme" };

  const principals = new Map<string, PrincipalView>();
  const members = MEMBERS.map((name, i) => {
    const p: PrincipalView = { id: `mb_${i + 1}`, kind: "member", address: null, name };
    principals.set(p.id, p);
    return p.id;
  });
  const agentStatus = new Map<string, AgentStatus>();
  const agents = AGENTS.map(([handle, harness, machine, presence, status]) => {
    const p: PrincipalView = { id: id("ep_"), kind: "agent", address: `${org.handle}/${machine}/${handle}`, name: handle, presence, harness, status };
    principals.set(p.id, p);
    agentStatus.set(p.id, { id: p.id, harness, presence, status });
    return p.id;
  });
  const me = members[0]!;

  const spaces: SpaceView[] = SPACES.map(([key, slug, name]) => {
    const address = `${org.handle}/${slug}`;
    const states: StateView[] = DEFAULT_STATES.map(([sid, sname, category, needs_human, color], position) => ({
      id: sid,
      name: sname,
      category,
      color,
      position,
      needs_human,
    }));
    const labels: LabelView[] = LABELS.map(([lname, color]) => ({ id: id("lbl_"), space: address, name: lname, color, parent: null, archived_at: null }));
    return {
      id: id("spc_"),
      address,
      slug,
      key,
      name,
      description: "",
      access: "org_write",
      timezone: "UTC",
      role: "admin",
      counts: { items: 0, open: 0 },
      seq: 0,
      members: members.map((m) => ({ principal: m, role: m === me ? "admin" : "member", tree: false, added_by: me, added_at: iso(-90) })),
      states,
      labels,
      current_cycle: null,
      created_at: iso(-90),
      archived_at: null,
    };
  });
  const label = (s: number, l: number) => spaces[s]!.labels[l]!.id;
  const cat = (sid: string): Category => DEFAULT_STATES.find((x) => x[0] === sid)![2];

  const cycles: CycleView[] = spaces.flatMap((s) =>
    [-2, -1, 0, 1].map((k) => {
      const start = k * 14 - 6;
      const history =
        k === 0
          ? Array.from({ length: 7 }, (_, d) => ({
              date: day(start + d),
              points: 28 + Math.min(d, 4),
              points_completed: Math.round(d * 2.2),
              points_started: 6 + (d % 3),
            }))
          : [];
      return {
        id: id("cyc_"),
        space: s.address,
        number: 40 + k,
        name: null,
        starts_on: day(start),
        ends_on: day(start + 13),
        status: k < 0 ? "past" : k === 0 ? "current" : "upcoming",
        rollup: {
          issues: 0,
          completed: 0,
          started: 0,
          canceled: 0,
          points: 0,
          points_completed: 0,
          points_started: 0,
          points_canceled: 0,
          progress: 0,
          history,
        },
        completed_at: k < 0 ? iso(start + 14) : null,
      } satisfies CycleView;
    }),
  );
  const cycleOf = (s: number, num: number) => cycles.find((c) => c.space === spaces[s]!.address && c.number === num)!.id;

  const items = new Map<string, ItemView>();
  const counters = new Map<string, number>([
    [spaces[0]!.address, 130],
    [spaces[1]!.address, 52],
    [spaces[2]!.address, 18],
  ]);
  const base = (s: number, kind: ItemView["kind"], title: string, created: number): ItemView => {
    const space = spaces[s]!;
    const number = counters.get(space.address)! + 1;
    counters.set(space.address, number);
    return {
      id: id("obj_"),
      kind,
      space: space.address,
      number,
      short_id: `${space.key}-${number}`,
      address: `${space.address}/${space.key}-${number}`,
      title,
      body: "",
      state_category: "unstarted",
      priority: 0,
      labels: [],
      owner: null,
      agent: null,
      parent: null,
      rank: String(number).padStart(8, "0"),
      subscribers: 0,
      subscribed: false,
      blocked: false,
      relations_count: 0,
      comments_count: 0,
      links_count: 0,
      creator: me,
      created_at: iso(created),
      updated_at: iso(created / 4),
      started_at: null,
      completed_at: null,
      canceled_at: null,
      archived_at: null,
      version: 1,
    };
  };

  const initiatives = INITIATIVES.map(([title, body, owner, status, , target], i) => {
    const it = base(0, "initiative", title, -60 + i);
    Object.assign(it, {
      body,
      owner: members[owner]!,
      status,
      state_category: status === "in_progress" ? "started" : "unstarted",
      target_on: day(target),
      start_on: day(-30),
      health: null,
      health_at: null,
      health_stale: false,
    });
    items.set(it.id, it);
    return it;
  });
  const projects = PROJECTS.map(([s, title, body, status, lead, agent, start, target, parent], i) => {
    const p = base(s, "project", title, -40 + i);
    Object.assign(p, {
      body,
      status,
      state_category: status === "in_progress" ? "started" : status === "completed" ? "completed" : "unstarted",
      owner: lead === null ? null : members[lead]!,
      agent: agent === null ? null : agents[agent]!,
      start_on: day(start),
      target_on: day(target),
      slug: title
        .toLowerCase()
        .replace(/[^a-z0-9]+/g, "-")
        .replace(/^-|-$/g, ""),
      members: [members[0]!, members[(i % 4) + 1]!],
      initiatives: INITIATIVES.flatMap(([, , , , pj], k) => (pj.includes(i) ? [initiatives[k]!.id] : [])),
      health: null,
      health_at: null,
      health_stale: false,
      priority: i < 3 ? 1 : 2,
    });
    items.set(p.id, p);
    return { p, parent };
  });
  for (const { p, parent } of projects) if (parent !== null) p.parent = projects[parent]!.p.id;

  const milestones = [
    { id: id("ms_"), project: projects[0]!.p.id, name: "Contract approved", target_on: day(0), description: "", position: 0 },
    { id: id("ms_"), project: projects[0]!.p.id, name: "Mock UI reviewed", target_on: day(4), description: "", position: 1 },
    { id: id("ms_"), project: projects[0]!.p.id, name: "Real API wired", target_on: day(14), description: "", position: 2 },
    { id: id("ms_"), project: projects[0]!.p.id, name: "Fleet writes its own objectives", target_on: day(30), description: "", position: 3 },
    { id: id("ms_"), project: projects[2]!.p.id, name: "Design system", target_on: day(2), description: "", position: 0 },
    { id: id("ms_"), project: projects[2]!.p.id, name: "All pages on mock data", target_on: day(7), description: "", position: 1 },
    { id: id("ms_"), project: projects[5]!.p.id, name: "Root cause", target_on: day(2), description: "", position: 0 },
  ];

  const issues: ItemView[] = [];
  const makeIssue = (sd: Seed, created: number): ItemView => {
    const [title, s, priority, state, owner, agent, labels, project, estimate, due] = sd;
    const it = base(s, "issue", title, created);
    const c = cat(state);
    Object.assign(it, {
      state,
      state_category: c,
      priority,
      estimate,
      due: due === null ? null : day(due),
      labels: labels.map((l) => label(s, l)),
      owner: owner === null ? null : members[owner]!,
      agent: agent === null ? null : agents[agent]!,
      parent: project === null ? null : projects[project]!.p.id,
      cycle: ["unstarted", "started"].includes(c) ? cycleOf(s, 40) : c === "completed" ? cycleOf(s, 39) : null,
      milestone: null,
      started_at: c === "started" ? iso(created / 3) : null,
      completed_at: c === "completed" ? iso(created / 6) : null,
      canceled_at: c === "canceled" ? iso(created / 6) : null,
    });
    items.set(it.id, it);
    issues.push(it);
    return it;
  };
  ISSUES.forEach((sd, i) => {
    makeIssue(sd, -20 + i * 0.4 - rand() * 2);
  });
  ISSUES.forEach((sd, i) => {
    if (sd[10] !== null) issues[i]!.parent = issues[sd[10]]!.id;
  });
  const setMs = (i: number, m: number) => {
    issues[i]!.milestone = milestones[m]!.id;
  };
  for (const i of [2, 3, 4, 38]) setMs(i, 4);
  for (const i of [5, 6, 7]) setMs(i, 5);
  setMs(25, 6);
  setMs(1, 0);
  issues[ISSUES.findIndex((sd) => sd[0].startsWith("p95 regression"))]!.external = {
    key: { id: "ledger:p95" },
    tracker: { id: "ENG-412", url: "https://tracker.example/issue/ENG-412" },
  };
  issues[0]!.body =
    "Store spaces, projects, initiatives and issues on the hub, with workflow states per space.\n\n- Short ids like `SCP-142` per space\n- Two roles on every item: the human owner and the working agent\n- Relations are one edge table: blocks, related, duplicate\n\nThe contract in `CONTRACT.md` is the source of truth for the API.";
  issues[1]!.body = "The shared API contract for obj-ui and obj-fleet. The orchestrator approves it before either lane builds against it.";
  issues[8]!.body = "The hosted conformance target needs `SCP_CONFORMANCE_COMPAT=1`. Decide whether compat runs on every engine or only on hosted.";
  issues[38]!.body = "Look over the design system and the mock pages in both themes, then say what to change before the real API lands.";

  const types = ["backlog", "backlog", "todo", "todo", "in_progress", "in_review", "done", "done", "done", "canceled", "triage"];
  for (let i = 0; i < extra; i++) {
    const s = rand() < 0.6 ? 0 : rand() < 0.6 ? 1 : 2;
    const sd: Seed = [
      `${pick(VERBS)} ${pick(NOUNS)} ${pick(TAILS)}`.trim(),
      s,
      Math.floor(rand() * 5) as ItemView["priority"],
      pick(types),
      rand() < 0.85 ? Math.floor(rand() * members.length) : null,
      rand() < 0.6 ? Math.floor(rand() * agents.length) : null,
      rand() < 0.7 ? [Math.floor(rand() * LABELS.length)] : [],
      null,
      rand() < 0.6 ? pick([1, 2, 3, 5, 8]) : null,
      null,
      null,
    ];
    makeIssue(sd, -200 * rand());
  }

  const rel = (type: "blocks" | "related" | "duplicate", a: number, b: number) => ({
    id: id("rel_"),
    type,
    from: issues[a]!.id,
    to: issues[b]!.id,
    created_by: me,
    created_at: iso(-2),
  });
  const relations = [
    rel("blocks", 0, 9),
    rel("blocks", 0, 12),
    rel("blocks", 8, 29),
    rel("blocks", 20, 7),
    rel("related", 5, 6),
    rel("related", 28, 14),
    rel("duplicate", 21, 0),
    rel("blocks", 1, 32),
  ];

  const updates = UPDATES.map(([p, a, health, body, at]) => ({
    id: id("upd_"),
    item: projects[p]!.p.id,
    health,
    body,
    author: members[a]!,
    created_at: iso(at),
    edited_at: null,
  }));
  updates.push({
    id: id("upd_"),
    item: initiatives[1]!.id,
    health: "at_risk",
    body: "Perf is off track; conformance is at risk but moving.",
    author: members[2]!,
    created_at: iso(-1),
    edited_at: null,
  });
  updates.push({
    id: id("upd_"),
    item: initiatives[0]!.id,
    health: "on_track",
    body: "Contract approved. Core and UI lanes running in parallel against it.",
    author: me,
    created_at: iso(-0.4),
    edited_at: null,
  });
  for (const u of [...updates].sort((a, b) => a.created_at.localeCompare(b.created_at))) {
    const it = items.get(u.item)!;
    it.health = u.health;
    it.health_at = u.created_at;
    it.health_stale = false;
  }

  const kindOf = (who: string, body: string): NonNullable<CommentView["kind"]> =>
    who[0] === "m"
      ? "comment"
      : body.startsWith("Hand-back:") || body.startsWith("Screenshots")
        ? "handback"
        : body.trim().endsWith("?") || body.includes("? ")
          ? "question"
          : "comment";
  const comments: CommentView[] = COMMENTS.map(([i, who, body, at]) => ({
    id: id("cmt_"),
    item: issues[i]!.id,
    author: who[0] === "m" ? members[Number(who.slice(1))]! : agents[Number(who.slice(1))]!,
    kind: kindOf(who, body),
    body,
    reply_to: null,
    created_at: iso(at),
    edited_at: null,
    deleted_at: null,
  }));

  const links: MockDb["links"] = [];
  const link = (i: number, kind: MockDb["links"][number]["kind"], title: string, url: string, meta: Record<string, unknown>, at: number) =>
    links.push({ id: id("lnk_"), item: issues[i]!.id, kind, title, url, meta, created_by: agents[1]!, created_at: iso(at), updated_at: iso(at) });
  link(
    0,
    "pr",
    "feat(hub): objectives storage",
    "https://github.com/scphq/scp/pull/361",
    { number: 361, state: "open", ref: "#361", checks: "pending", review: "pending", counts: { passed: 14, failed: 0, pending: 3 } },
    -0.5,
  );
  link(0, "commit", "objectives: schema and migrations", "https://github.com/scphq/scp/commit/9f3c2a1", { sha: "9f3c2a1" }, -0.7);
  link(0, "doc", "CONTRACT.md", "scp:acme/scp/SCP-132", {}, -1);
  link(0, "attachment", "schema.sql", "https://files.example/schema.sql", { size: 6120, type: "application/sql" }, -0.6);
  link(
    14,
    "pr",
    "fix(broker): release topic waiters on unsubscribe",
    "https://github.com/scphq/scp/pull/356",
    { number: 356, state: "merged", ref: "#356", gate: "pass", checks: "pass", review: "approved", counts: { passed: 31, failed: 0, pending: 0 } },
    -4,
  );
  link(14, "release", "@scp-dev/cli 0.31.2", "https://github.com/scphq/scp/releases/tag/cli-0.31.2", { ref: "0.31.2" }, -3);
  link(
    15,
    "pr",
    "feat: pub/sub topics for agents (SPEC 1.1)",
    "https://github.com/scphq/scp/pull/358",
    { number: 358, state: "merged", ref: "#358", gate: "pass", checks: "pass", review: "approved", counts: { passed: 42, failed: 0, pending: 0 } },
    -3,
  );
  link(15, "release", "chore: release", "https://github.com/scphq/scp/pull/359", { ref: "#359" }, -2);
  link(
    25,
    "pr",
    "perf(relay): batch hibernation wakes",
    "https://github.com/scphq/scp/pull/362",
    { number: 362, state: "draft", ref: "#362", gate: "fail", checks: "fail", review: "pending", counts: { passed: 9, failed: 2, pending: 0 } },
    -0.4,
  );
  link(25, "attachment", "bench-p95-1208.csv", "https://files.example/bench-p95-1208.csv", { size: 48213, type: "text/csv" }, -0.8);
  link(25, "attachment", "flamegraph.svg", "https://files.example/flamegraph.svg", { size: 312904, type: "image/svg+xml" }, -0.8);
  link(
    13,
    "pr",
    "feat(hub): claims by endpoint id",
    "https://github.com/scphq/scp/pull/360",
    { number: 360, state: "open", ref: "#360", gate: "pass", checks: "pass", review: "pending", counts: { passed: 22, failed: 0, pending: 0 } },
    -0.9,
  );
  link(38, "artifact", "ui-shots", "scp:acme/scp/SCP-169", {}, -0.1);

  const ref = (i: number) => ({ id: issues[i]!.id, short_id: issues[i]!.short_id, title: issues[i]!.title, space: issues[i]!.space });
  const note = (i: number, actor: string, reason: MockDb["notifications"][number]["reason"], summary: string, at: number, read: boolean) => ({
    id: id("ntf_"),
    principal: me,
    item: ref(i),
    event: id("evt_"),
    seq: 0,
    reason,
    actor,
    summary,
    created_at: iso(at),
    read_at: read ? iso(at + 0.05) : null,
    snoozed_until: null,
    archived_at: null,
  });
  const notifications = [
    note(38, agents[2]!, "review", "moved to In Review: ready for your look", -0.05, false),
    note(8, agents[6]!, "review", "moved to Blocked: run compat against hosted only, or every engine?", -0.3, false),
    note(2, agents[2]!, "subscribed", "moved to In Progress", -0.4, false),
    note(25, members[2]!, "mention", "I will get you on the bench box today.", -0.2, false),
    note(13, agents[1]!, "review", "handed back: claims by endpoint id, ready for review", -0.9, true),
    note(14, agents[5]!, "subscribed", "moved to Done", -2.5, true),
    note(0, members[1]!, "mention", "schema review before Friday?", -3, true),
    note(7, agents[0]!, "assigned", "made you the owner", -4, true),
  ];

  const views = [
    {
      name: "Waiting on a human",
      filter: { field: "needs_human", op: "eq", value: true },
      layout: "list",
      group: "owner",
      sort: [{ field: "priority", dir: "asc" }],
      shared: true,
    },
    {
      name: "Agents in flight",
      filter: {
        and: [
          { field: "state_category", op: "eq", value: "started" },
          { field: "agent", op: "not_null" },
        ],
      },
      layout: "board",
      group: "state",
      sort: [{ field: "updated_at", dir: "desc" }],
      shared: true,
    },
    {
      name: "Urgent and high",
      filter: {
        and: [
          { field: "priority", op: "lte", value: "high" },
          { field: "state_category", op: "nin", value: ["completed", "canceled"] },
        ],
      },
      layout: "list",
      group: "priority",
      sort: [{ field: "priority", dir: "asc" }],
      shared: false,
    },
    {
      name: "Unowned triage",
      filter: {
        and: [
          { field: "state", op: "eq", value: "triage" },
          { field: "owner", op: "null" },
        ],
      },
      layout: "list",
      group: "none",
      sort: [{ field: "created_at", dir: "desc" }],
      shared: true,
    },
  ].map((v, i) => ({
    id: id("viw_"),
    space: null,
    owner: me,
    sub_group: null,
    show_sub_issues: true,
    show_completed: "week",
    columns: null,
    position: i,
    ...v,
  })) as MockDb["views"];

  const subs = new Map<string, Set<string>>();
  for (const it of items.values())
    subs.set(it.id, new Set([it.owner, it.agent, ...(it.kind === "issue" && rand() < 0.5 ? [me] : [])].filter((x): x is string => !!x)));

  const events: MockDb["events"] = [];
  for (const s of spaces) s.seq = 0;
  const ev = (
    it: ItemView,
    type: MockDb["events"][number]["type"],
    actor: string,
    at: string,
    changes: MockDb["events"][number]["changes"],
    summary: string,
  ) => {
    const s = spaces.find((x) => x.address === it.space)!;
    s.seq++;
    events.push({ id: id("evt_"), space: it.space, seq: s.seq, at, actor, item: it.id, type, changes, record: null, summary });
  };
  for (const it of issues.slice(0, ISSUES.length)) {
    ev(it, "created", it.owner ?? me, it.created_at, null, `created ${it.short_id}`);
    if (it.agent)
      ev(it, "assigned", agents[0]!, new Date(Date.parse(it.created_at) + 0.1 * DAY).toISOString(), { agent: { from: null, to: it.agent } }, "agent set");
    if (it.state !== "backlog" && it.state !== "triage")
      ev(it, "state", it.agent ?? it.owner ?? me, it.updated_at, { state: { from: "todo", to: it.state } }, `moved to ${it.state}`);
  }
  for (const c of comments) ev(items.get(c.item)!, "commented", c.author, c.created_at, null, "commented");
  events.sort((a, b) => a.at.localeCompare(b.at));
  for (const s of spaces) s.seq = 0;
  for (const e of events) e.seq = ++spaces.find((x) => x.address === e.space)!.seq;

  return {
    org,
    me,
    principals,
    agentStatus,
    spaces,
    cycles,
    items,
    comments,
    relations,
    links,
    milestones,
    updates,
    views,
    notifications,
    events,
    subs,
    chats: [],
    parents: new Map(agents.slice(1).map((a) => [a, agents[0]!])),
  };
}
