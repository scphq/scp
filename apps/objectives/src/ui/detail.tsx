import { type ReactNode, useRef, useState } from "react";
import { categoryOf, type Index, PRIORITY_NAMES, relationsOf, stateOf } from "../data/query";
import { useDetail, useIndex, useStore } from "../data/store";
import type { ActivityEntry, Actor, Comment, ExternalRef, Issue, Link } from "../data/types";
import { AgentBar } from "./agent";
import { setUi, toast } from "./app-state";
import { I, PriorityIcon, StatusIcon } from "./icons";
import { AgentAvatar, ago, Avatar, fmtDate, Kbd, LabelChip, Markdown, MOD, daysUntil } from "./kit";
import { openPicker } from "./picker";
import { href, navigate, onLink, setParam } from "./router";

export function IssueDetailView({ issue, mode }: { issue: Issue; mode: "panel" | "page" }) {
  const ix = useIndex();
  const store = useStore();
  const d = useDetail(issue.id);
  const space = ix.ws.spaces.find((s) => s.id === issue.spaceId);
  const narrow = mode === "panel";
  const save = (title: string) => {
    if (title.trim() && title.trim() !== issue.title) void store.mutate({ op: "issue.update", ids: [issue.id], patch: { title: title.trim() } });
  };

  const main = (
    <div className={`detail-main${narrow ? " narrow" : ""}`}>
      <h1
        className="d-title"
        contentEditable
        suppressContentEditableWarning
        spellCheck={false}
        onBlur={(e) => save(e.currentTarget.textContent ?? "")}
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === "Enter") {
            e.preventDefault();
            e.currentTarget.blur();
          }
          if (e.key === "Escape") {
            e.currentTarget.textContent = issue.title;
            e.currentTarget.blur();
          }
        }}
      >
        {issue.title}
      </h1>
      <RoleCards issue={issue} ix={ix} />
      <AgentBar issue={issue} />
      <Decision issue={issue} ix={ix} />
      {narrow && <Props issue={issue} ix={ix} compact />}
      <div className={`d-desc${d?.body ? "" : " placeholder"}`}>{d ? d.body ? <Markdown text={d.body} /> : "No description." : issue.excerpt}</div>
      <SubIssues issue={issue} ix={ix} />
      <Relations issue={issue} ix={ix} />
      <Links links={d?.links ?? []} />
      <Activity issue={issue} ix={ix} comments={d?.comments ?? []} activity={d?.activity ?? []} />
    </div>
  );

  if (mode === "page")
    return (
      <div className="detail-scroll">
        <div className="detail-page">
          {main}
          <aside className="detail-aside" aria-label="Properties">
            <Props issue={issue} ix={ix} />
          </aside>
        </div>
      </div>
    );
  return (
    <section className="detail" aria-label={`${issue.key} ${issue.title}`}>
      <div className="detail-bar">
        {space && <span>{space.name}</span>}
        <I.chevron size={10} />
        <span style={{ color: "var(--fg)" }}>{issue.key}</span>
        <span style={{ marginLeft: "auto" }} />
        <button
          type="button"
          className="icon-btn"
          aria-label="Copy address"
          title="Copy address"
          onClick={() => {
            void navigator.clipboard?.writeText(issue.address);
            toast(`Copied ${issue.address}`);
          }}
        >
          <I.copy size={14} />
        </button>
        <a
          className="icon-btn"
          href={href(`/issue/${issue.key}`)}
          onClick={(e) => onLink(e, `/issue/${issue.key}`)}
          aria-label="Open full page"
          title="Open full page"
        >
          <I.expand size={14} />
        </a>
        <button type="button" className="icon-btn" aria-label="Close" title="Close (Esc)" onClick={() => setParam("peek", null)}>
          <I.close size={14} />
        </button>
      </div>
      <div className="detail-scroll">{main}</div>
    </section>
  );
}

function RoleCard({
  k,
  actor,
  empty,
  onClick,
  extra,
}: {
  k: string;
  actor: Actor | undefined;
  empty: string;
  onClick(e: React.MouseEvent<HTMLButtonElement>): void;
  extra?: ReactNode;
}) {
  return (
    <button type="button" className="role-card" onClick={onClick} aria-label={`${k}: ${actor?.name ?? empty}`}>
      {actor?.kind === "agent" || k === "Agent" ? <AgentAvatar actor={actor} lg /> : <Avatar actor={actor} lg />}
      <span className="k">{k}</span>
      <span className="v">
        {actor ? actor.name : <span style={{ color: "var(--dim)", fontWeight: 400 }}>{empty}</span>}
        {actor?.address && <small>{actor.address}</small>}
      </span>
      {extra}
    </button>
  );
}

/** the two roles, side by side and first: who decides, and who is doing the work right now */
function RoleCards({ issue, ix }: { issue: Issue; ix: Index }) {
  const owner = issue.ownerId ? ix.actor.get(issue.ownerId) : undefined;
  const agent = issue.agentId ? ix.actor.get(issue.agentId) : undefined;
  return (
    <div className="role-cards">
      <RoleCard k="Owner" actor={owner} empty="No owner" onClick={(e) => openPicker("owner", [issue.id], e.currentTarget)} />
      <RoleCard
        k="Agent"
        actor={agent}
        empty="No agent working on it"
        onClick={(e) => openPicker("agent", [issue.id], e.currentTarget)}
        extra={
          agent && (
            <span className="note">
              <span style={{ color: agent.presence === "online" ? "var(--acc)" : "var(--dim)" }}>{agent.presence ?? "offline"}</span>
              {agent.status && ` · ${agent.status.state}: ${agent.status.note}`}
            </span>
          )
        }
      />
    </div>
  );
}

function Decision({ issue, ix }: { issue: Issue; ix: Index }) {
  const store = useStore();
  const st = stateOf(ix, issue);
  if (!st?.needsHuman) return null;
  const mine = issue.ownerId === ix.ws.me;
  const move = (stateId: string, what: string) => {
    void store.mutate({ op: "issue.update", ids: [issue.id], patch: { stateId } });
    toast(what);
  };
  const blocked = st.id === "blocked";
  const triage = st.category === "triage";
  return (
    <div className="decision" role="status">
      <StatusIcon state={st} />
      <div className="what">
        <b>{mine ? "Waiting on you" : `Waiting on ${issue.ownerId ? ix.actor.get(issue.ownerId)?.name : "an owner"}`}</b>
        <span className="small">
          {blocked ? "The agent is blocked and needs a decision." : triage ? "New and untriaged: accept it or decline it." : "Ready for review."}
        </span>
      </div>
      {triage ? (
        <>
          <button type="button" className="btn small" onClick={() => move("canceled", "Declined")}>
            Decline
          </button>
          <button type="button" className="btn small primary" onClick={() => move("backlog", "Accepted to Backlog")}>
            Accept
          </button>
        </>
      ) : blocked ? (
        <button type="button" className="btn small primary" onClick={() => move("in_progress", "Unblocked")}>
          Unblock
        </button>
      ) : (
        <>
          <button type="button" className="btn small" onClick={() => move("in_progress", "Sent back to In Progress")}>
            Send back
          </button>
          <button type="button" className="btn small primary" onClick={() => move("done", "Approved")}>
            Approve
          </button>
        </>
      )}
    </div>
  );
}

function Prop({
  label,
  children,
  unset,
  onClick,
}: {
  label: string;
  children: ReactNode;
  unset?: boolean;
  onClick?(e: React.MouseEvent<HTMLButtonElement>): void;
}) {
  return (
    <div className="prop">
      <span>{label}</span>
      <button type="button" className={`prop-v${unset ? " unset" : ""}`} onClick={onClick} aria-label={label}>
        {children}
      </button>
    </div>
  );
}

function Props({ issue, ix, compact }: { issue: Issue; ix: Index; compact?: boolean }) {
  const store = useStore();
  const st = stateOf(ix, issue);
  const project = issue.projectId ? ix.project.get(issue.projectId) : undefined;
  const milestone = issue.milestoneId ? ix.ws.milestones.find((m) => m.id === issue.milestoneId) : undefined;
  const cycle = issue.cycleId ? ix.ws.cycles.find((c) => c.id === issue.cycleId) : undefined;
  const labels = issue.labelIds.map((l) => ix.ws.labels.find((x) => x.id === l)).filter((l) => !!l);
  const parent = issue.parentId ? ix.issue.get(issue.parentId) : undefined;
  const owner = issue.ownerId ? ix.actor.get(issue.ownerId) : undefined;
  const agent = issue.agentId ? ix.actor.get(issue.agentId) : undefined;
  const pick = (k: Parameters<typeof openPicker>[0]) => (e: React.MouseEvent<HTMLButtonElement>) => openPicker(k, [issue.id], e.currentTarget);
  const done = ["completed", "canceled"].includes(categoryOf(ix, issue));
  return (
    <div className="props" style={compact ? { marginTop: 20, gridTemplateColumns: "1fr 1fr", columnGap: 16 } : undefined}>
      <Prop label="Status" onClick={pick("state")}>
        <StatusIcon state={st} />
        {st?.name}
      </Prop>
      <Prop label="Priority" onClick={pick("priority")} unset={issue.priority === 0}>
        <PriorityIcon p={issue.priority} />
        {PRIORITY_NAMES[issue.priority]}
      </Prop>
      {!compact && (
        <>
          <Prop label="Owner" onClick={pick("owner")} unset={!owner}>
            <Avatar actor={owner} />
            {owner?.name ?? "No owner"}
          </Prop>
          <Prop label="Agent" onClick={pick("agent")} unset={!agent}>
            <AgentAvatar actor={agent} />
            {agent?.name ?? "No agent"}
          </Prop>
        </>
      )}
      <Prop label="Labels" onClick={pick("labels")} unset={labels.length === 0}>
        {labels.length ? (
          <span className="wrap">
            {labels.map((l) => (
              <LabelChip key={l.id} label={l} />
            ))}
          </span>
        ) : (
          "Add labels"
        )}
      </Prop>
      <Prop label="Estimate" onClick={pick("estimate")} unset={issue.estimate === null}>
        {issue.estimate === null ? "No estimate" : `${issue.estimate} point${issue.estimate === 1 ? "" : "s"}`}
      </Prop>
      <Prop label="Due" onClick={pick("due")} unset={!issue.due}>
        {issue.due ? <DueFull day={issue.due} done={done} /> : "No due date"}
      </Prop>
      <Prop label="Project" onClick={pick("project")} unset={!project}>
        <I.project size={14} />
        {project?.name ?? "No project"}
      </Prop>
      {project && (
        <Prop label="Milestone" onClick={pick("milestone")} unset={!milestone}>
          {milestone ? `${milestone.name} · ${fmtDate(milestone.targetOn)}` : "No milestone"}
        </Prop>
      )}
      {ix.caps.has("objectives.cycles") && ix.ws.cycles.some((c) => c.spaceId === issue.spaceId) && (
        <Prop label="Cycle" onClick={pick("cycle")} unset={!cycle}>
          <I.cycle size={14} />
          {cycle ? `Cycle ${cycle.number}${cycle.status === "current" ? " (current)" : ""}` : "No cycle"}
        </Prop>
      )}
      {parent && (
        <Prop label="Parent" onClick={() => navigate(`?peek=${parent.key}`)}>
          <StatusIcon state={stateOf(ix, parent)} />
          <span className="mono" style={{ color: "var(--dim)", fontSize: 11, whiteSpace: "nowrap" }}>
            {parent.key}
          </span>
          <span style={{ overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>{parent.title}</span>
        </Prop>
      )}
      <Prop label="Subscribers" onClick={() => void store.mutate({ op: "issue.subscribe", id: issue.id, on: !issue.subscribed })}>
        <I.bell size={14} />
        {issue.subscribers}
        <span style={{ color: "var(--dim)" }}>{issue.subscribed ? "· subscribed" : "· subscribe"}</span>
      </Prop>
      {!!issue.external?.length && <External refs={issue.external} />}
      {!compact && (
        <>
          <div className="aside-sep" />
          <div className="aside-label">Address</div>
          <div className="mono" style={{ fontSize: 11, color: "var(--dim)", overflowWrap: "anywhere" }}>
            {issue.address}
          </div>
          <div className="aside-sep" />
          <div className="aside-label">Keyboard</div>
          <div className="small" style={{ display: "grid", gap: 6, color: "var(--dim)", fontSize: 12 }}>
            <span>
              <Kbd keys={["S"]} /> status <Kbd keys={["P"]} /> priority <Kbd keys={["O"]} /> owner <Kbd keys={["A"]} /> agent
            </span>
            <span>
              <Kbd keys={["L"]} /> labels <Kbd keys={["D"]} /> due <Kbd keys={[MOD, "K"]} /> everything
            </span>
          </div>
        </>
      )}
    </div>
  );
}

/** the item's entries in external trackers: the system, and the id linked to its url */
function External({ refs }: { refs: ExternalRef[] }) {
  return (
    <div className="external" style={{ gridColumn: "1 / -1", display: "grid", gap: 4, fontSize: 12 }}>
      <div className="aside-sep" />
      <div className="aside-label">External</div>
      {refs.map((e) => {
        const href = e.url ? safeUrl(e.url) : undefined;
        return (
          <div key={e.system} className="external-ref" style={{ display: "flex", gap: 8, minWidth: 0 }}>
            <span style={{ color: "var(--dim)" }}>{e.system}</span>
            {href ? (
              <a className="mono" href={href} target="_blank" rel="noreferrer noopener" style={{ overflowWrap: "anywhere" }}>
                {e.id}
              </a>
            ) : (
              <span className="mono" style={{ overflowWrap: "anywhere" }}>
                {e.id}
              </span>
            )}
          </div>
        );
      })}
    </div>
  );
}

function DueFull({ day, done }: { day: string; done: boolean }) {
  const n = daysUntil(day);
  const rel = n === 0 ? "today" : n === 1 ? "tomorrow" : n === -1 ? "yesterday" : n > 0 ? `in ${n} days` : `${-n} days ago`;
  const cls = done ? "" : n < 0 ? " late" : n <= 2 ? " soon" : "";
  return (
    <>
      <span className={`due${cls}`} style={{ fontSize: 13, fontFamily: "var(--sans)" }}>
        {fmtDate(day, true)}
      </span>
      <span style={{ color: "var(--dim)", fontSize: 12 }}>{rel}</span>
    </>
  );
}

function SubIssues({ issue, ix }: { issue: Issue; ix: Index }) {
  const subs = ix.children.get(issue.id) ?? [];
  const done = subs.filter((s) => categoryOf(ix, s) === "completed").length;
  return (
    <div className="section">
      <div className="section-head">
        <h2>Sub-issues</h2>
        <span className="n">{subs.length ? `${done}/${subs.length}` : ""}</span>
        <button
          type="button"
          className="btn small end"
          onClick={() =>
            setUi({ create: { open: true, spaceId: issue.spaceId, parentId: issue.id, ...(issue.projectId ? { projectId: issue.projectId } : {}) } })
          }
        >
          <I.plus size={12} /> Add
        </button>
      </div>
      <div className="mini-rows">
        {subs.map((s) => (
          <MiniRow key={s.id} issue={s} ix={ix} />
        ))}
      </div>
    </div>
  );
}

export function MiniRow({ issue, ix, prefix }: { issue: Issue; ix: Index; prefix?: ReactNode }) {
  const owner = issue.ownerId ? ix.actor.get(issue.ownerId) : undefined;
  const agent = issue.agentId ? ix.actor.get(issue.agentId) : undefined;
  return (
    <a className="row" href={href(`/issue/${issue.key}`)} onClick={(e) => onLink(e, `?peek=${issue.key}`)}>
      {prefix}
      <PriorityIcon p={issue.priority} />
      <span className="key">{issue.key}</span>
      <StatusIcon state={stateOf(ix, issue)} />
      <span className="title">{issue.title}</span>
      <span className="fill" />
      <span className="roles">
        <Avatar actor={owner} />
        <AgentAvatar actor={agent} />
      </span>
    </a>
  );
}

function Relations({ issue, ix }: { issue: Issue; ix: Index }) {
  const d = useDetail(issue.id);
  const store = useStore();
  const rels = relationsOf(ix, issue.id, d?.relations ?? []);
  const add = useRef<HTMLButtonElement>(null);
  const [menu, setMenu] = useState(false);
  return (
    <div className="section">
      <div className="section-head">
        <h2>Relations</h2>
        <span className="n">{rels.length || ""}</span>
        <span className="end" style={{ display: "flex", gap: 6, position: "relative" }}>
          <button ref={add} type="button" className="btn small" onClick={() => setMenu((m) => !m)} aria-expanded={menu}>
            <I.plus size={12} /> Add
          </button>
          {menu && (
            <span className="pop" style={{ position: "absolute", right: 0, top: 30, width: 200 }} role="menu">
              <span className="pop-list" style={{ display: "block" }}>
                {(["blocks", "blocked by", "related", "duplicate"] as const).map((k) => (
                  <button
                    key={k}
                    type="button"
                    className="opt"
                    role="menuitem"
                    onClick={() => {
                      setMenu(false);
                      openPicker("relation", [issue.id], add.current, k);
                    }}
                  >
                    {k === "duplicate" ? "Duplicate of" : k[0]!.toUpperCase() + k.slice(1)}
                  </button>
                ))}
              </span>
            </span>
          )}
        </span>
      </div>
      <div className="mini-rows">
        {rels.map((r) => (
          <MiniRow
            key={r.id}
            issue={r.issue}
            ix={ix}
            prefix={
              <span className="flag acc" style={r.kind === "blocked by" ? { background: "var(--warn-soft)", color: "var(--warn)" } : undefined}>
                {r.kind}
                <button
                  type="button"
                  aria-label="Remove relation"
                  style={{ display: "inline-grid", marginLeft: 2 }}
                  onClick={(e) => {
                    e.preventDefault();
                    e.stopPropagation();
                    void store.mutate({ op: "relation.delete", id: r.id, issueId: issue.id });
                  }}
                >
                  <I.close size={10} />
                </button>
              </span>
            }
          />
        ))}
      </div>
    </div>
  );
}

/** only web links open; anything else (scp: addresses included) stays inert text */
const KIND: Record<Comment["kind"], string> = {
  comment: "",
  question: "question",
  handback: "hand-back",
  ask: "asked live",
  answer: "answer",
  decision: "decision",
};

export function safeUrl(url: string): string | undefined {
  return /^https?:\/\//i.test(url) ? url : undefined;
}

function size(n: number | undefined): string {
  if (!n) return "";
  return n < 1024 ? `${n} B` : n < 1048576 ? `${Math.round(n / 1024)} KB` : `${(n / 1048576).toFixed(1)} MB`;
}

export function LinkRow({ l }: { l: Link }) {
  const state = l.meta.state;
  const glyph = l.kind === "pr" ? (state === "merged" ? "merged" : state === "open" ? "open" : "") : l.kind === "release" ? "release" : "";
  const icon =
    l.kind === "pr" ? (
      state === "merged" ? (
        <I.merged size={14} />
      ) : (
        <I.pr size={14} />
      )
    ) : l.kind === "commit" ? (
      <I.commit size={14} />
    ) : l.kind === "release" ? (
      <I.release size={14} />
    ) : l.kind === "doc" ? (
      <I.doc size={14} />
    ) : (
      <I.link size={14} />
    );
  const checks = l.meta.checks;
  const host = (() => {
    try {
      return new URL(l.url).host;
    } catch {
      return l.url;
    }
  })();
  return (
    <a className="link" href={safeUrl(l.url)} target="_blank" rel="noreferrer noopener">
      <span className={`glyph ${glyph}`}>{icon}</span>
      <span className="t">{l.title}</span>
      <span className="end">
        {l.meta.gate && (
          <span
            className={`flag${l.meta.gate === "pass" ? " acc" : ""}`}
            style={l.meta.gate === "pass" ? { background: "color-mix(in srgb, var(--ok) 12%, transparent)", color: "var(--ok)" } : undefined}
          >
            gate {l.meta.gate}
          </span>
        )}
      </span>
      <span className="s">
        <span>
          {l.kind === "pr"
            ? `${l.meta.ref ?? "PR"} · ${state ?? "open"}`
            : l.kind === "commit"
              ? (l.meta.sha ?? "commit")
              : l.kind === "release"
                ? (l.meta.ref ?? "release")
                : host}
        </span>
        {checks && (
          <span className="checks">
            <span className={checks === "pass" ? "good" : checks === "fail" ? "bad" : ""}>
              {checks === "pass" ? "CI passing" : checks === "fail" ? "CI failing" : "CI running"}
            </span>
            {l.meta.counts && (
              <span>
                {l.meta.counts.passed}/{l.meta.counts.passed + l.meta.counts.failed + l.meta.counts.pending}
              </span>
            )}
          </span>
        )}
        {l.meta.review && l.kind === "pr" && state !== "merged" && (
          <span className={l.meta.review === "changes_requested" ? "bad" : l.meta.review === "approved" ? "good" : ""}>
            {l.meta.review === "approved" ? "approved" : l.meta.review === "changes_requested" ? "changes requested" : "review pending"}
          </span>
        )}
        <span>{ago(l.at)}</span>
      </span>
    </a>
  );
}

function Links({ links }: { links: Link[] }) {
  const files = links.filter((l) => l.kind === "attachment");
  const rest = links.filter((l) => l.kind !== "attachment");
  const order = { pr: 0, release: 1, commit: 2, artifact: 3, doc: 4, other: 5, attachment: 6 };
  if (!links.length) return null;
  return (
    <>
      {rest.length > 0 && (
        <div className="section">
          <div className="section-head">
            <h2>Links</h2>
            <span className="n">{rest.length}</span>
          </div>
          <div className="links">
            {[...rest]
              .sort((a, b) => order[a.kind] - order[b.kind])
              .map((l) => (
                <LinkRow key={l.id} l={l} />
              ))}
          </div>
        </div>
      )}
      {files.length > 0 && (
        <div className="section">
          <div className="section-head">
            <h2>Attachments</h2>
            <span className="n">{files.length}</span>
          </div>
          <div className="files">
            {files.map((f) => (
              <a key={f.id} className="file" href={safeUrl(f.url)} target="_blank" rel="noreferrer noopener">
                <I.attachment size={16} />
                <span>
                  {f.title}
                  <small>
                    {size(f.meta.size)} · {ago(f.at)}
                  </small>
                </span>
              </a>
            ))}
          </div>
        </div>
      )}
    </>
  );
}

const OUTCOME: Record<string, string> = {
  live: "it had the message",
  waking: "it is waking",
  queued: "queued for when it is back",
  fresh: "asked for a fresh lane",
  throttled: "held back, woken too recently",
};
const WAKE_REASON: Record<string, string> = { explicit: "", comment: " by a comment", sent_back: " by a send-back", pr: " by a PR signal" };

export function describeEvent(ix: Index, issue: Issue, e: ActivityEntry): ReactNode {
  return describe(ix, issue, e);
}

function describe(ix: Index, issue: Issue, e: ActivityEntry): ReactNode {
  const ch = e.changes ?? {};
  if (e.type === "woke") {
    const target = typeof ch.target?.to === "string" ? (ix.actor.get(ch.target.to)?.name ?? "the agent") : "the agent";
    return (
      <>
        woke <b>{target}</b>
        {WAKE_REASON[String(ch.reason?.to)] ?? ""}: {OUTCOME[String(ch.outcome?.to)] ?? String(ch.outcome?.to ?? "")}
      </>
    );
  }
  if (e.type === "asked") return "asked the live agent";
  if (e.type === "answered") return "answered";
  if (e.type === "chat") return ch.state?.to === "ended" ? "ended a side chat" : "started a side chat";
  const name = (id: unknown) => (typeof id === "string" ? (ix.actor.get(id)?.name ?? id) : "nobody");
  const stateName = (id: unknown) => ix.state.get(`${issue.spaceId}/${String(id)}`)?.name ?? String(id);
  if (e.type === "created") return "created the issue";
  if (e.type === "state" && ch.state)
    return (
      <>
        moved it from <b>{stateName(ch.state.from)}</b> to <b>{stateName(ch.state.to)}</b>
      </>
    );
  if (e.type === "assigned") {
    if (ch.agent)
      return ch.agent.to ? (
        <>
          set the agent to <b>{name(ch.agent.to)}</b>
        </>
      ) : (
        "cleared the agent"
      );
    if (ch.owner)
      return ch.owner.to ? (
        <>
          made <b>{name(ch.owner.to)}</b> the owner
        </>
      ) : (
        "cleared the owner"
      );
  }
  if (ch.priority)
    return (
      <>
        set priority to <b>{PRIORITY_NAMES[ch.priority.to as 0]}</b>
      </>
    );
  return e.summary;
}

function Activity({ issue, ix, comments, activity }: { issue: Issue; ix: Index; comments: Comment[]; activity: ActivityEntry[] }) {
  const store = useStore();
  const [text, setText] = useState("");
  type Entry = { at: string; c?: Comment; e?: ActivityEntry };
  const feed: Entry[] = [
    ...comments.map((c) => ({ at: c.createdAt, c })),
    ...activity.filter((e) => e.type !== "commented").map((e) => ({ at: e.at, e })),
  ].sort((a, b) => a.at.localeCompare(b.at));
  const [sending, setSending] = useState(false);
  const send = async () => {
    if (!text.trim() || sending) return;
    setSending(true);
    try {
      await store.mutate({ op: "comment.create", issueId: issue.id, body: text.trim() });
      setText("");
    } catch (e) {
      toast(e instanceof Error ? e.message : "The comment did not post. Your text is kept.");
    } finally {
      setSending(false);
    }
  };
  return (
    <div className="section">
      <div className="section-head">
        <h2>Activity</h2>
        <span className="end small" style={{ color: "var(--dim)", fontSize: 12 }}>
          {issue.subscribers} subscribed
        </span>
      </div>
      <div className="feed">
        {feed.map((x) =>
          x.c ? (
            <div className="comment" key={x.c.id}>
              <div className="comment-head">
                {ix.actor.get(x.c.authorId)?.kind === "agent" ? (
                  <AgentAvatar actor={ix.actor.get(x.c.authorId)} />
                ) : (
                  <Avatar actor={ix.actor.get(x.c.authorId)} />
                )}
                <b>{ix.actor.get(x.c.authorId)?.name ?? "someone"}</b>
                {x.c.kind !== "comment" && <span className={`kind kind-${x.c.kind}`}>{KIND[x.c.kind]}</span>}
                <span className="t">{ago(x.c.createdAt)}</span>
              </div>
              <div className="comment-body">{x.c.deleted ? <i style={{ color: "var(--dim)" }}>Deleted</i> : <Markdown text={x.c.body} />}</div>
            </div>
          ) : (
            <div className="ev" key={x.e!.id}>
              {ix.actor.get(x.e!.actorId)?.kind === "agent" ? (
                <AgentAvatar actor={ix.actor.get(x.e!.actorId)} />
              ) : (
                <Avatar actor={ix.actor.get(x.e!.actorId)} />
              )}
              <span>
                <b>{ix.actor.get(x.e!.actorId)?.name ?? "system"}</b> {describe(ix, issue, x.e!)}
              </span>
              <span className="t">{ago(x.e!.at)}</span>
            </div>
          ),
        )}
      </div>
      <div className="composer">
        <textarea
          placeholder="Leave a comment. @ mentions reach agents as a message."
          value={text}
          onChange={(e) => setText(e.target.value)}
          aria-label="Comment"
          onKeyDown={(e) => {
            e.stopPropagation();
            if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
              e.preventDefault();
              void send();
            }
          }}
        />
        <div className="composer-foot">
          <span className="small" style={{ color: "var(--dim)", fontSize: 11, marginRight: "auto", paddingLeft: 6 }}>
            <Kbd keys={[MOD, "↵"]} /> to send
          </span>
          <button type="button" className="btn small primary" onClick={() => void send()} disabled={!text.trim() || sending}>
            Comment
          </button>
        </div>
      </div>
    </div>
  );
}
