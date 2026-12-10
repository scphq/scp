import { useEffect, useMemo, useState } from "react";
import { type Chips, toChips, toFilter } from "../data/filter";
import { categoryOf, group, type Index, OPEN, query, stateOf } from "../data/query";
import { useDecisionContext, useIndex, useStore } from "../data/store";
import type { DecisionReason, Issue, View } from "../data/types";
import type { WireFilter } from "../data/wire";
import { setUi, toast, useUi } from "../ui/app-state";
import { Board } from "../ui/board";
import { AgentBar } from "../ui/agent";
import { describeEvent, IssueDetailView, LinkRow, MiniRow } from "../ui/detail";
import { I, PriorityIcon, StatusIcon } from "../ui/icons";
import { ago, AgentAvatar, Avatar, HealthBadge, Kbd, Markdown, today } from "../ui/kit";
import { IssueList } from "../ui/list";
import { activeList, type ListController, registerList } from "../ui/list-registry";
import { href, navigate, onLink } from "../ui/router";
import { Bar } from "../ui/shell";
import { type Display, FilterBar } from "../ui/toolbar";

export function Empty({ title, children }: { title: string; children?: React.ReactNode }) {
  return (
    <div className="empty">
      <h3>{title}</h3>
      <div>{children}</div>
    </div>
  );
}

function and(...fs: (WireFilter | null)[]): WireFilter | null {
  const list = fs.filter((f): f is WireFilter => !!f);
  return list.length === 0 ? null : list.length === 1 ? list[0]! : { and: list };
}

function IssuesBody({ issues, display, spaceId, categories }: { issues: Issue[]; display: Display; spaceId?: string; categories?: string[] | null }) {
  const ix = useIndex();
  const groups = useMemo(() => {
    const all = group(ix, issues, display.layout === "board" && display.group === "none" ? "state" : display.group, spaceId);
    return all.filter((g) => {
      if (g.issues.length) return true;
      if (display.layout !== "board" || display.group !== "state") return false;
      const st = ix.ws.states.find((s) => s.id === g.value && (!spaceId || s.spaceId === spaceId));
      return !categories || (!!st && categories.includes(st.category));
    });
  }, [ix, issues, display.group, display.layout, spaceId, categories]);
  if (display.layout === "board") return <div className="content">{<Board groups={groups} by={display.group === "none" ? "state" : display.group} />}</div>;
  return (
    <IssueList
      groups={groups}
      onAdd={display.group === "state" ? (g) => setUi({ create: { open: true, ...(spaceId ? { spaceId } : {}), stateId: String(g.value) } }) : undefined}
      empty={
        <Empty title="No issues here">
          Press <Kbd keys={["C"]} /> to create one.
        </Empty>
      }
    />
  );
}

export function SpaceIssues({ slug, layout }: { slug: string; layout: "list" | "board" }) {
  const ix = useIndex();
  const store = useStore();
  const space = ix.ws.spaces.find((s) => s.slug === slug);
  const [chips, setChips] = useState<Chips>({});
  const [display, setDisplay] = useState<Display>({ group: "state", sort: [{ field: "priority", dir: "asc" }], layout });
  const [tab, setTab] = useState<"active" | "backlog" | "all">("active");
  useEffect(() => setDisplay((d) => ({ ...d, layout })), [layout]);
  const cats = tab === "active" ? ["unstarted", "started"] : tab === "backlog" ? ["triage", "backlog"] : null;
  const issues = useMemo(() => {
    if (!space) return [];
    return query(
      ix,
      and({ field: "space", op: "eq", value: space.address }, cats ? { field: "state_category", op: "in", value: cats } : null, toFilter(chips)),
      display.sort,
    );
  }, [ix, space, chips, display.sort, cats?.join()]);
  if (!space) return <Empty title="No such space" />;
  const saveView = async () => {
    const d = await store.mutate({
      op: "view.save",
      view: {
        name: `${space.name}: ${Object.keys(chips).join(", ") || "all"}`,
        spaceId: space.id,
        shared: false,
        layout: display.layout,
        filter: and({ field: "space", op: "eq", value: space.address }, toFilter(chips)),
        group: display.group,
        sort: display.sort,
        showCompleted: "week",
      },
    });
    toast("View saved");
    if (d.id) navigate(`/views/${d.id}`);
  };
  return (
    <>
      <Bar crumbs={[{ label: space.name, path: `/s/${slug}` }, { label: "Issues" }]} icon={<span className="space-key">{space.key.slice(0, 2)}</span>}>
        <span className="seg" role="tablist">
          {(["active", "backlog", "all"] as const).map((t) => (
            <button key={t} type="button" role="tab" aria-selected={tab === t} onClick={() => setTab(t)}>
              {t === "active" ? "Active" : t === "backlog" ? "Backlog" : "All issues"}
            </button>
          ))}
        </span>
        <button type="button" className="btn small primary" onClick={() => setUi({ create: { open: true, spaceId: space.id } })}>
          <I.plus size={12} /> New issue
        </button>
      </Bar>
      <FilterBar
        chips={chips}
        onChange={setChips}
        spaceId={space.id}
        display={display}
        onDisplay={(d) => {
          setDisplay(d);
          if (d.layout !== display.layout) navigate(`/s/${slug}${d.layout === "board" ? "/board" : ""}`);
        }}
        extra={
          ix.caps.has("objectives.views") &&
          Object.keys(chips).length > 0 && (
            <button type="button" className="chip" onClick={() => void saveView()}>
              Save view
            </button>
          )
        }
      />
      <IssuesBody issues={issues} display={display} spaceId={space.id} categories={cats} />
    </>
  );
}

export function MyIssues({ tab }: { tab: "owned" | "agents" | "subscribed" }) {
  const ix = useIndex();
  const [display, setDisplay] = useState<Display>({ group: "state", sort: [{ field: "priority", dir: "asc" }], layout: "list" });
  const issues = useMemo(() => {
    const me = ix.ws.me;
    const open = (i: Issue) => OPEN.includes(categoryOf(ix, i));
    const pick = (i: Issue) => (tab === "owned" ? i.ownerId === me : tab === "agents" ? i.ownerId === me && !!i.agentId : i.subscribed);
    return query(ix, null, display.sort).filter((i) => open(i) && pick(i));
  }, [ix, tab, display.sort]);
  return (
    <>
      <Bar crumbs={[{ label: "My issues" }]} icon={<I.my size={15} />}>
        <span className="seg">
          {(
            [
              ["owned", "Owned by me", "/my"],
              ["agents", "With an agent", "/my/agents"],
              ["subscribed", "Subscribed", "/my/subscribed"],
            ] as const
          ).map(([t, l, p]) => (
            <a key={t} href={href(p)} onClick={(e) => onLink(e, p)} aria-current={tab === t ? "page" : undefined}>
              {l}
            </a>
          ))}
        </span>
      </Bar>
      <FilterBar chips={{}} onChange={() => {}} display={display} onDisplay={setDisplay} />
      <IssuesBody issues={issues} display={display} />
    </>
  );
}

/** a view's filter within its space, with completed work cut as its `show_completed` says */
export function viewScope(ix: Index, v: View, filter: WireFilter | null): WireFilter | null {
  const space = v.spaceId ? ix.ws.spaces.find((s) => s.id === v.spaceId) : undefined;
  const open: WireFilter = { field: "state_category", op: "nin", value: ["completed", "canceled"] };
  const week = new Date(Date.parse(`${today()}T00:00:00Z`) - 7 * 86_400_000).toISOString();
  const completed: WireFilter | null =
    v.showCompleted === "none" ? open : v.showCompleted === "week" ? { or: [open, { field: "completed_at", op: "gte", value: week }] } : null;
  return and(space ? { field: "space", op: "eq", value: space.address } : null, completed, filter);
}

export function ViewsList() {
  const ix = useIndex();
  return (
    <>
      <Bar crumbs={[{ label: "Views" }]} icon={<I.views size={15} />} />
      <div className="content table-rows">
        <div className="trow thead" style={{ gridTemplateColumns: "minmax(0,1fr) 120px 100px 80px 90px" }}>
          <span>Name</span>
          <span>Owner</span>
          <span>Layout</span>
          <span>Issues</span>
          <span>Shared</span>
        </div>
        {ix.ws.views.map((v) => (
          <a
            key={v.id}
            className="trow"
            href={href(`/views/${v.id}`)}
            onClick={(e) => onLink(e, `/views/${v.id}`)}
            style={{ gridTemplateColumns: "minmax(0,1fr) 120px 100px 80px 90px" }}
          >
            <span className="name">
              <span className="pj-glyph">
                <I.views size={12} />
              </span>
              <span>{v.name}</span>
            </span>
            <span className="dim" style={{ display: "flex", gap: 6, alignItems: "center" }}>
              <Avatar actor={ix.actor.get(v.ownerId)} />
              {ix.actor.get(v.ownerId)?.name}
            </span>
            <span className="dim">{v.layout}</span>
            <span className="dim mono">{query(ix, viewScope(ix, v, v.filter)).length}</span>
            <span className="dim">{v.shared ? "Shared" : "Private"}</span>
          </a>
        ))}
      </div>
    </>
  );
}

export function ViewPage({ id }: { id: string }) {
  const ix = useIndex();
  const store = useStore();
  const view = ix.ws.views.find((v) => v.id === id);
  const [chips, setChips] = useState<Chips | null>(null);
  const [display, setDisplay] = useState<Display | null>(null);
  if (!view) return <Empty title="No such view" />;
  const base = toChips(view.filter);
  const curChips = chips ?? base ?? {};
  const curDisplay = display ?? {
    group: view.group,
    sort: view.sort.length ? view.sort : [{ field: "priority", dir: "asc" }],
    layout: view.layout === "timeline" ? "list" : view.layout,
  };
  const filter = chips ? toFilter(chips) : view.filter;
  const issues = query(ix, viewScope(ix, view, filter), curDisplay.sort);
  const dirty = chips !== null || display !== null;
  const save = (v: View) => {
    void store.mutate({ op: "view.save", view: { ...v, filter, group: curDisplay.group, sort: curDisplay.sort, layout: curDisplay.layout } });
    setChips(null);
    setDisplay(null);
    toast("View updated");
  };
  return (
    <>
      <Bar crumbs={[{ label: "Views", path: "/views" }, { label: view.name }]} icon={<I.views size={15} />}>
        <span className="due">{issues.length} issues</span>
        {view.shared && <span className="chip">Shared</span>}
      </Bar>
      {base === null && chips === null ? (
        <div className="toolbar">
          <span className="chip on">Custom filter</span>
          <span className="due">{JSON.stringify(view.filter).slice(0, 80)}</span>
        </div>
      ) : (
        <FilterBar
          chips={curChips}
          onChange={setChips}
          display={curDisplay}
          onDisplay={setDisplay}
          extra={
            dirty && (
              <button type="button" className="chip on" onClick={() => save(view)}>
                Save changes
              </button>
            )
          }
        />
      )}
      <IssuesBody issues={issues} display={curDisplay} />
    </>
  );
}

export function IssuePage({ issueKey }: { issueKey: string }) {
  const ix = useIndex();
  const issue = ix.byKey.get(issueKey.toLowerCase());
  useEffect(() => {
    if (issue) setUi({ focus: issue.id, selection: [] });
  }, [issue]);
  if (!issue) return <Empty title={`No issue ${issueKey}`} />;
  const space = ix.ws.spaces.find((s) => s.id === issue.spaceId);
  const project = issue.projectId ? ix.project.get(issue.projectId) : undefined;
  return (
    <>
      <Bar
        crumbs={[
          { label: space?.name ?? "", path: `/s/${space?.slug}` },
          ...(project ? [{ label: project.name, path: `/project/${project.key}` }] : []),
          { label: issue.key },
        ]}
        icon={<StatusIcon state={stateOf(ix, issue)} />}
      />
      <IssueDetailView key={issue.id} issue={issue} mode="page" />
    </>
  );
}

const REASONS: Record<DecisionReason, [string, string]> = {
  review: ["Needs your decision", "Yours, in a state that waits on a human: review, blocked or triage."],
  blocked: ["Blocked on someone", "Yours, blocked by an open item that has no agent on it."],
  mention: ["Mentioned you", "Unread mentions and review requests."],
  unassigned: ["Started, no agent", "Yours, in progress, but nobody is working on it."],
};

export function Decisions() {
  const ix = useIndex();
  const focus = useUi((s) => s.focus);
  const rows = ix.decisions;
  const current = rows.find((r) => r.issue.id === focus) ?? rows[0];
  useEffect(() => {
    const ids = rows.map((r) => r.issue.id);
    const c: ListController = {
      move(delta) {
        const k = ids.indexOf(String(current?.issue.id));
        const next = rows[Math.max(0, Math.min(rows.length - 1, k < 0 ? 0 : k + delta))];
        if (!next) return;
        setUi({ focus: next.issue.id });
        document.getElementById(`dq-${next.issue.id}`)?.scrollIntoView({ block: "nearest" });
      },
      toggle() {},
      open() {
        if (current) navigate(`/issue/${current.issue.key}`);
      },
      peek() {},
      ids: () => ids,
    };
    return registerList(c);
  }, [rows, current]);
  const mine = rows.filter((r) => r.reason === "review").length;
  const blocked = rows.filter((r) => stateOf(ix, r.issue)?.id === "blocked").length;
  const oldest = rows.reduce<string | null>((a, r) => (!a || r.issue.updatedAt < a ? r.issue.updatedAt : a), null);
  return (
    <>
      <Bar crumbs={[{ label: "Decisions" }]} icon={<I.decision size={15} />}>
        <span className="due">
          {mine} need you · {blocked} agents blocked · oldest {oldest ? ago(oldest) : "-"}
        </span>
      </Bar>
      {rows.length === 0 ? (
        <Empty title="Nothing waits on you">Agents are unblocked and reviews are done.</Empty>
      ) : (
        <div className="dq">
          <div
            className="dq-list"
            role="listbox"
            aria-label="Decisions"
            tabIndex={0}
            aria-activedescendant={current ? `dq-${current.issue.id}` : undefined}
            onKeyDown={(e) => {
              if (e.key === "ArrowDown" || e.key === "ArrowUp") {
                e.preventDefault();
                e.stopPropagation();
                activeList()?.move(e.key === "ArrowDown" ? 1 : -1);
              }
            }}
          >
            {(Object.keys(REASONS) as DecisionReason[]).map((reason) => {
              const list = rows.filter((r) => r.reason === reason);
              if (!list.length) return null;
              return (
                <section key={reason} aria-label={REASONS[reason][0]}>
                  <div className="group-head" style={{ position: "static" }} title={REASONS[reason][1]}>
                    <span>{REASONS[reason][0]}</span>
                    <span className="n">{list.length}</span>
                  </div>
                  {list.map(({ issue }) => {
                    const st = stateOf(ix, issue);
                    const agent = issue.agentId ? ix.actor.get(issue.agentId) : undefined;
                    return (
                      <div
                        key={issue.id}
                        id={`dq-${issue.id}`}
                        className="dq-item compact"
                        role="option"
                        aria-selected={current?.issue.id === issue.id}
                        aria-current={current?.issue.id === issue.id}
                        onClick={() => setUi({ focus: issue.id })}
                      >
                        <StatusIcon state={st} />
                        <div className="l1">
                          <PriorityIcon p={issue.priority} size={12} />
                          <span className="title">{issue.title}</span>
                        </div>
                        <div className="l2">
                          <span className="mono" style={{ color: "var(--dim)" }}>
                            {issue.key}
                          </span>
                          <AgentAvatar actor={agent} />
                          <span
                            style={{
                              overflow: "hidden",
                              textOverflow: "ellipsis",
                              whiteSpace: "nowrap",
                              color: agent?.status?.state === "blocked" ? "var(--warn)" : "var(--dim)",
                            }}
                          >
                            {agent ? (agent.status?.note ?? agent.name) : "No agent"}
                          </span>
                          <span className="due" style={{ marginLeft: "auto" }}>
                            {ago(issue.updatedAt)}
                          </span>
                        </div>
                      </div>
                    );
                  })}
                </section>
              );
            })}
          </div>
          <div className="dq-pane">{current && <DecisionPane key={current.issue.id} issue={current.issue} reason={current.reason} />}</div>
        </div>
      )}
    </>
  );
}

/** everything a decision needs on one screen: the ask, the last hand-back, PRs and CI, activity, related items, and the agent */
function DecisionPane({ issue, reason }: { issue: Issue; reason: DecisionReason }) {
  const ix = useIndex();
  const store = useStore();
  const ctx = useDecisionContext(issue.id);
  const st = stateOf(ix, issue);
  const owner = issue.ownerId ? ix.actor.get(issue.ownerId) : undefined;
  const move = (stateId: string, what: string) => {
    void store.mutate({ op: "issue.update", ids: [issue.id], patch: { stateId } });
    toast(`${issue.key}: ${what}`);
  };
  const who = (id: string | null | undefined) => (id ? ix.actor.get(id) : undefined);
  const q = ctx?.question;
  const lu = ctx?.lastUpdate;
  return (
    <div className="dq-pane-in">
      <div style={{ display: "flex", alignItems: "center", gap: 8 }}>
        <StatusIcon state={st} />
        <span className="due">{issue.key}</span>
        <span className="chip" style={{ height: 20 }}>
          {st?.name}
        </span>
        <span className="due">{REASONS[reason][0]}</span>
        <span style={{ marginLeft: "auto", display: "inline-flex", gap: 6 }}>
          <a className="btn small" href={href(`/issue/${issue.key}`)} onClick={(e) => onLink(e, `/issue/${issue.key}`)}>
            <I.expand size={12} /> Open issue
          </a>
        </span>
      </div>
      <h1 className="d-title" style={{ marginTop: 12, fontSize: 22 }}>
        {issue.title}
      </h1>
      <div className="due" style={{ marginTop: 6, display: "flex", alignItems: "center", gap: 6, fontFamily: "var(--sans)", fontSize: 12 }}>
        <Avatar actor={owner} /> {owner?.name ?? "No owner"} owns it · updated {ago(issue.updatedAt)}
      </div>
      {q && (
        <div className="ctx-card q">
          <div className="k">
            {q.kind === "question"
              ? `${who(q.by)?.name ?? "The agent"} asks`
              : q.kind === "status"
                ? `${who(q.by)?.name ?? "The agent"} is ${who(q.by)?.status?.state ?? "waiting"}`
                : "Waiting in"}
            {q.at && <span className="t">{ago(q.at)}</span>}
          </div>
          <div className="body">
            <Markdown text={q.text} />
          </div>
        </div>
      )}
      <div className="decide">
        {st?.id === "blocked" ? (
          <>
            <button type="button" className="btn primary" onClick={() => move("in_progress", "unblocked")}>
              Unblock
            </button>
            <span className="due">or answer below: a comment that names the agent wakes it</span>
          </>
        ) : st?.category === "triage" ? (
          <>
            <button type="button" className="btn primary" onClick={() => move("backlog", "accepted")}>
              Accept
            </button>
            <button type="button" className="btn" onClick={() => move("canceled", "declined")}>
              Decline
            </button>
          </>
        ) : reason === "review" ? (
          <>
            <button type="button" className="btn primary" onClick={() => move("done", "approved")}>
              Approve
            </button>
            <button type="button" className="btn" onClick={() => move("in_progress", "sent back, waking the lane")}>
              Send back
            </button>
          </>
        ) : null}
      </div>
      <AgentBar issue={issue} />
      {lu && (
        <div className="ctx-card">
          <div className="k">
            {lu.kind === "handback" ? "Last hand-back" : lu.kind === "answer" ? "Last answer" : "Last status update"}
            {lu.health && <HealthBadge health={lu.health} />}
            <span style={{ letterSpacing: 0, textTransform: "none" }}>{who(lu.by)?.name}</span>
            <span className="t">{ago(lu.at)}</span>
          </div>
          <div className="body">
            <Markdown text={lu.text} />
          </div>
        </div>
      )}
      {ctx && ctx.prs.length > 0 && (
        <div className="section" style={{ marginTop: 24 }}>
          <div className="section-head">
            <h2>Pull requests</h2>
            <span className="n">{ctx.prs.length}</span>
            {ctx.checksFailing > 0 && <span className="flag">{ctx.checksFailing} failing CI</span>}
            {ctx.reviewPending > 0 && <span className="flag acc">{ctx.reviewPending} awaiting review</span>}
          </div>
          <div className="links">
            {ctx.prs.map((l) => (
              <LinkRow key={l.id} l={l} />
            ))}
          </div>
        </div>
      )}
      {ctx && ctx.related.length > 0 && (
        <div className="section" style={{ marginTop: 24 }}>
          <div className="section-head">
            <h2>Related</h2>
            <span className="n">{ctx.related.length}</span>
          </div>
          <div className="mini-rows">
            {ctx.related.map((r) => (
              <MiniRow
                key={`${r.relation}-${r.issue.id}`}
                issue={ix.issue.get(r.issue.id) ?? r.issue}
                ix={ix}
                prefix={<span className={`flag${r.relation === "blocked_by" ? "" : " acc"}`}>{r.relation.replace("_", " ")}</span>}
              />
            ))}
          </div>
        </div>
      )}
      {ctx && ctx.activity.length > 0 && (
        <div className="section" style={{ marginTop: 24 }}>
          <div className="section-head">
            <h2>Recent activity</h2>
          </div>
          <div className="feed">
            {ctx.activity.slice(0, 8).map((e) => (
              <div className="ev" key={e.id}>
                {who(e.actorId)?.kind === "agent" ? <AgentAvatar actor={who(e.actorId)} /> : <Avatar actor={who(e.actorId)} />}
                <span>
                  <b>{who(e.actorId)?.name ?? "system"}</b> {describeEvent(ix, issue, e)}
                </span>
                <span className="t">{ago(e.at)}</span>
              </div>
            ))}
          </div>
        </div>
      )}
      <Composer issue={issue} />
    </div>
  );
}

function Composer({ issue }: { issue: Issue }) {
  const store = useStore();
  const ix = useIndex();
  const [text, setText] = useState("");
  const agent = issue.agentId ? ix.actor.get(issue.agentId) : undefined;
  const send = async () => {
    if (!text.trim()) return;
    try {
      await store.mutate({ op: "comment.create", issueId: issue.id, body: text.trim() });
      setText("");
      toast(agent && text.includes(`@${agent.name}`) ? `Commented, waking ${agent.name}` : "Commented");
    } catch (e) {
      toast(e instanceof Error ? e.message : "Not posted. Your text is kept.");
    }
  };
  return (
    <div className="composer" style={{ marginTop: 24 }}>
      <textarea
        placeholder={agent ? `Answer here. Mention @${agent.name} to wake the lane with your answer.` : "Comment"}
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
        {agent && (
          <button
            type="button"
            className="btn small"
            style={{ marginRight: "auto" }}
            onClick={() => setText((t) => (t.includes(`@${agent.name}`) ? t : `@${agent.name} ${t}`))}
          >
            @{agent.name}
          </button>
        )}
        <button type="button" className="btn small primary" disabled={!text.trim()} onClick={() => void send()}>
          Comment
        </button>
      </div>
    </div>
  );
}

export function Peek({ issueKey }: { issueKey: string }) {
  const ix = useIndex();
  const issue = ix.byKey.get(issueKey.toLowerCase());
  if (!issue) return null;
  return <IssueDetailView key={issue.id} issue={issue} mode="panel" />;
}
