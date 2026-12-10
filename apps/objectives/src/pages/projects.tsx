import { useMemo, useRef, useState } from "react";
import { group, projectIssues, progress, stateOf } from "../data/query";
import { useIndex, useStore } from "../data/store";
import type { Health, Initiative, Project, Rollup } from "../data/types";
import { toast } from "../ui/app-state";
import { I, StatusIcon } from "../ui/icons";
import { AgentAvatar, ago, Avatar, fmtDate, HealthBadge, Meter, now, Ring, today } from "../ui/kit";
import { IssueList } from "../ui/list";
import { type Option, Picker } from "../ui/picker";
import { href, onLink } from "../ui/router";
import { Bar } from "../ui/shell";
import { Empty } from "./issues";

const STATUS: Record<Project["status"], string> = {
  backlog: "Backlog",
  planned: "Planned",
  in_progress: "In progress",
  paused: "Paused",
  completed: "Completed",
  canceled: "Canceled",
};

function ratio(r: Rollup | null): number {
  return r?.progress ?? 0;
}

function startedRatio(r: Rollup | null): number {
  if (!r) return 0;
  const d = r.points - r.points_canceled;
  return d ? r.points_started / d : 0;
}

function Pct({ r }: { r: Rollup | null }) {
  return (
    <span className="mono" style={{ fontSize: 11, color: "var(--dim)", width: 32, textAlign: "right" }}>
      {Math.round(ratio(r) * 100)}%
    </span>
  );
}

const COLS = "minmax(0,1fr) 110px 150px 150px 90px 150px";

function ProjectRow({ p, depth = 0 }: { p: Project; depth?: number }) {
  const ix = useIndex();
  const lead = p.leadId ? ix.actor.get(p.leadId) : undefined;
  const agent = p.agentId ? ix.actor.get(p.agentId) : undefined;
  return (
    <a className="trow" href={href(`/project/${p.key}`)} onClick={(e) => onLink(e, `/project/${p.key}`)} style={{ gridTemplateColumns: COLS }}>
      <span className={`name${depth ? " indent" : ""}`}>
        <span className="pj-glyph">
          <I.project size={12} />
        </span>
        <span>{p.name}</span>
        <span className="dim mono" style={{ fontSize: 11, fontWeight: 400 }}>
          {STATUS[p.status]}
        </span>
      </span>
      <HealthBadge health={p.health} stale={p.healthStale} />
      <span className="dim" style={{ display: "flex", gap: 6, alignItems: "center" }}>
        <Avatar actor={lead} />
        {lead?.name ?? "No lead"}
      </span>
      <span className="dim" style={{ display: "flex", gap: 6, alignItems: "center", minWidth: 0 }}>
        <AgentAvatar actor={agent} />
        <span className="mono" style={{ fontSize: 11, overflow: "hidden", textOverflow: "ellipsis" }}>
          {agent?.name ?? "none"}
        </span>
      </span>
      <span className="dim mono" style={{ fontSize: 11 }}>
        {fmtDate(p.targetOn)}
      </span>
      <span style={{ display: "flex", gap: 8, alignItems: "center" }}>
        <Meter ratio={ratio(p.rollup)} started={startedRatio(p.rollup)} width={90} />
        <Pct r={p.rollup} />
      </span>
    </a>
  );
}

export function ProjectsList({ slug }: { slug: string | null }) {
  const ix = useIndex();
  const space = slug ? ix.ws.spaces.find((s) => s.slug === slug) : undefined;
  const projects = ix.ws.projects.filter((p) => !space || p.spaceId === space.id);
  const top = projects.filter((p) => !p.parentId || !projects.some((x) => x.id === p.parentId));
  return (
    <>
      <Bar crumbs={space ? [{ label: space.name, path: `/s/${space.slug}` }, { label: "Projects" }] : [{ label: "Projects" }]} icon={<I.project size={15} />} />
      <div className="content table-rows">
        <div className="trow thead" style={{ gridTemplateColumns: COLS }}>
          <span>Project</span>
          <span>Health</span>
          <span>Lead</span>
          <span>Agent</span>
          <span>Target</span>
          <span>Progress</span>
        </div>
        {top.map((p) => (
          <div key={p.id}>
            <ProjectRow p={p} />
            {projects
              .filter((c) => c.parentId === p.id)
              .map((c) => (
                <ProjectRow key={c.id} p={c} depth={1} />
              ))}
          </div>
        ))}
      </div>
    </>
  );
}

function Updates({ targetId }: { targetId: string }) {
  const ix = useIndex();
  const store = useStore();
  const [body, setBody] = useState("");
  const [health, setHealth] = useState<Health>("on_track");
  const [pick, setPick] = useState<DOMRect | null>(null);
  const list = ix.ws.updates.filter((u) => u.targetId === targetId).sort((a, b) => b.at.localeCompare(a.at));
  const opts: Option[] = (["on_track", "at_risk", "off_track"] as Health[]).map((h) => ({
    key: h,
    label: h.replace("_", " "),
    icon: <HealthBadge health={h} />,
    selected: h === health,
  }));
  return (
    <div className="section" style={{ marginTop: 0 }}>
      <div className="section-head">
        <h2>Status updates</h2>
        <span className="n">{list.length}</span>
      </div>
      <div className="composer">
        <textarea
          placeholder="Write an update: what moved, what is at risk."
          value={body}
          onChange={(e) => setBody(e.target.value)}
          aria-label="Status update"
          onKeyDown={(e) => e.stopPropagation()}
        />
        <div className="composer-foot">
          <button type="button" className="chip" style={{ marginRight: "auto" }} onClick={(e) => setPick(e.currentTarget.getBoundingClientRect())}>
            <HealthBadge health={health} />
          </button>
          <button
            type="button"
            className="btn small primary"
            disabled={!body.trim()}
            onClick={async () => {
              try {
                await store.mutate({ op: "update.create", targetId, health, body: body.trim() });
                setBody("");
                toast("Update posted");
              } catch (e) {
                toast(e instanceof Error ? e.message : "The update did not post. Your text is kept.");
              }
            }}
          >
            Post update
          </button>
        </div>
      </div>
      {pick && (
        <Picker
          anchor={{ x: pick.left, y: pick.top, w: pick.width, h: pick.height }}
          options={opts}
          placeholder="Health..."
          onPick={(k) => setHealth(k as Health)}
          onClose={() => setPick(null)}
        />
      )}
      {list.map((u) => (
        <div className="update" key={u.id}>
          <div className="update-head">
            <HealthBadge health={u.health} />
            <Avatar actor={ix.actor.get(u.authorId)} />
            <span>{ix.actor.get(u.authorId)?.name}</span>
            <span className="t">{ago(u.at)}</span>
          </div>
          <p>{u.body}</p>
        </div>
      ))}
    </div>
  );
}

function Fact({ k, children }: { k: string; children: React.ReactNode }) {
  return (
    <div className="fact">
      <span className="k">{k}</span>
      <span className="v">{children}</span>
    </div>
  );
}

export function ProjectPage({ projectKey, tab }: { projectKey: string; tab: "overview" | "issues" | "updates" }) {
  const ix = useIndex();
  const p = ix.ws.projects.find((x) => x.key.toLowerCase() === projectKey.toLowerCase());
  const issues = useMemo(() => (p ? projectIssues(ix, p.id) : []), [ix, p]);
  const groups = useMemo(() => group(ix, issues, "state", p?.spaceId), [ix, issues, p]);
  if (!p) return <Empty title="No such project" />;
  const lead = p.leadId ? ix.actor.get(p.leadId) : undefined;
  const agent = p.agentId ? ix.actor.get(p.agentId) : undefined;
  const space = ix.ws.spaces.find((s) => s.id === p.spaceId);
  const parent = p.parentId ? ix.project.get(p.parentId) : undefined;
  const subs = ix.ws.projects.filter((x) => x.parentId === p.id);
  const milestones = ix.ws.milestones.filter((m) => m.projectId === p.id).sort((a, b) => a.position - b.position);
  const pr = progress(ix, issues);
  const tabs = (
    <span className="seg">
      {(
        [
          ["overview", "Overview", ""],
          ["issues", `Issues ${issues.length}`, "/issues"],
          ["updates", "Updates", "/updates"],
        ] as const
      ).map(([t, l, s]) => (
        <a key={t} href={href(`/project/${p.key}${s}`)} onClick={(e) => onLink(e, `/project/${p.key}${s}`)} aria-current={tab === t ? "page" : undefined}>
          {l}
        </a>
      ))}
    </span>
  );
  const crumbs = [
    { label: space?.name ?? "", path: `/s/${space?.slug}/projects` },
    ...(parent ? [{ label: parent.name, path: `/project/${parent.key}` }] : []),
    { label: p.name },
  ];
  if (tab === "issues")
    return (
      <>
        <Bar crumbs={crumbs} icon={<I.project size={15} />}>
          {tabs}
        </Bar>
        <IssueList groups={groups} empty={<Empty title="No issues in this project" />} />
      </>
    );
  return (
    <>
      <Bar crumbs={crumbs} icon={<I.project size={15} />}>
        {tabs}
      </Bar>
      <div className="content">
        <div className="page">
          <div className="page-head">
            <div style={{ flex: 1 }}>
              <div style={{ display: "flex", gap: 10, alignItems: "center" }}>
                <span className="due">{p.key}</span>
                <span className="chip" style={{ height: 20 }}>
                  {STATUS[p.status]}
                </span>
                <HealthBadge health={p.health} stale={p.healthStale} />
              </div>
              <h1 className="page-title" style={{ marginTop: 10 }}>
                {p.name}
              </h1>
              <p className="page-lead">{p.body}</p>
            </div>
          </div>
          <div className="facts">
            <Fact k="Lead">
              <Avatar actor={lead} />
              {lead?.name ?? "No lead"}
            </Fact>
            <Fact k="Agent">
              <AgentAvatar actor={agent} />
              <span className="mono" style={{ fontSize: 12 }}>
                {agent?.name ?? "none"}
              </span>
            </Fact>
            <Fact k="Members">
              <span className="subs">
                {p.memberIds.map((m) => (
                  <Avatar key={m} actor={ix.actor.get(m)} />
                ))}
              </span>
            </Fact>
            <Fact k="Dates">
              <span className="mono" style={{ fontSize: 12 }}>
                {fmtDate(p.startOn)} to {fmtDate(p.targetOn)}
              </span>
            </Fact>
            <Fact k="Progress">
              <span className="big-num">{Math.round(pr.ratio * 100)}%</span>
              <Meter ratio={pr.ratio} started={pr.total ? pr.started / pr.total : 0} width={80} />
            </Fact>
            <Fact k="Scope">
              <span className="mono" style={{ fontSize: 12 }}>
                {pr.done}/{pr.total} pts · {issues.length} issues
              </span>
            </Fact>
          </div>
          <div className="cols-2">
            <div>{tab === "updates" ? <Updates targetId={p.id} /> : <Overview p={p} />}</div>
            <div>
              <div className="section" style={{ marginTop: 0 }}>
                <div className="section-head">
                  <h2>Milestones</h2>
                  <span className="n">{milestones.length}</span>
                </div>
                <div className="milestones">
                  {milestones.length === 0 && (
                    <span className="due" style={{ padding: "10px 0" }}>
                      No milestones
                    </span>
                  )}
                  {milestones.map((m) => {
                    const its = issues.filter((i) => i.milestoneId === m.id);
                    const r = progress(ix, its);
                    const done = its.length > 0 && r.ratio === 1;
                    return (
                      <div className={`milestone${done ? " done" : ""}`} key={m.id}>
                        <span className="d" />
                        <span>
                          {m.name}
                          <br />
                          <small>
                            {fmtDate(m.targetOn)} · {its.length} issues
                          </small>
                        </span>
                        <Ring ratio={r.ratio} />
                      </div>
                    );
                  })}
                </div>
              </div>
              {subs.length > 0 && (
                <div className="section">
                  <div className="section-head">
                    <h2>Sub-projects</h2>
                    <span className="n">{subs.length}</span>
                  </div>
                  {subs.map((s) => (
                    <a
                      key={s.id}
                      className="milestone"
                      href={href(`/project/${s.key}`)}
                      onClick={(e) => onLink(e, `/project/${s.key}`)}
                      style={{ gridTemplateColumns: "18px minmax(0,1fr) auto" }}
                    >
                      <span className="pj-glyph">
                        <I.project size={11} />
                      </span>
                      <span>
                        {s.name}
                        <br />
                        <small>
                          <HealthBadge health={s.health} />
                        </small>
                      </span>
                      <Ring ratio={ratio(s.rollup)} />
                    </a>
                  ))}
                </div>
              )}
              {tab !== "updates" && <LatestUpdate targetId={p.id} projectKey={p.key} />}
            </div>
          </div>
        </div>
      </div>
    </>
  );
}

function Overview({ p }: { p: Project }) {
  const ix = useIndex();
  const issues = projectIssues(ix, p.id);
  const groups = group(ix, issues, "state", p.spaceId).filter((g) => g.issues.length);
  return (
    <div className="section" style={{ marginTop: 0 }}>
      <div className="section-head">
        <h2>Issues by status</h2>
      </div>
      <div style={{ display: "grid", gap: 1, marginTop: 10, border: "1px solid var(--line-soft)", background: "var(--line-soft)" }}>
        {groups.map((g) => {
          const first = g.issues[0]!;
          return (
            <div key={g.key} style={{ display: "flex", alignItems: "center", gap: 10, padding: "10px 12px", background: "var(--bg)" }}>
              <StatusIcon state={stateOf(ix, first)} />
              <span style={{ width: 110 }}>{g.label}</span>
              <span className="meter" style={{ flex: 1 }}>
                <i style={{ width: `${(g.issues.length / issues.length) * 100}%`, background: "var(--faint)" }} />
              </span>
              <span className="mono" style={{ width: 28, textAlign: "right", fontSize: 11, color: "var(--dim)" }}>
                {g.issues.length}
              </span>
            </div>
          );
        })}
      </div>
    </div>
  );
}

function LatestUpdate({ targetId, projectKey }: { targetId: string; projectKey: string }) {
  const ix = useIndex();
  const u = ix.ws.updates.filter((x) => x.targetId === targetId).sort((a, b) => b.at.localeCompare(a.at))[0];
  if (!u) return null;
  return (
    <div className="section">
      <div className="section-head">
        <h2>Latest update</h2>
        <a className="end due" href={href(`/project/${projectKey}/updates`)} onClick={(e) => onLink(e, `/project/${projectKey}/updates`)}>
          All updates
        </a>
      </div>
      <div className="update" style={{ borderBottom: 0 }}>
        <div className="update-head">
          <HealthBadge health={u.health} />
          <span className="t">{ago(u.at)}</span>
        </div>
        <p>{u.body}</p>
      </div>
    </div>
  );
}

const ICOLS = "minmax(0,1fr) 110px 150px 90px 90px 150px";

export function Initiatives() {
  const ix = useIndex();
  return (
    <>
      <Bar crumbs={[{ label: "Initiatives" }]} icon={<I.initiative size={15} />} />
      <div className="content table-rows">
        <div className="trow thead" style={{ gridTemplateColumns: ICOLS }}>
          <span>Initiative</span>
          <span>Health</span>
          <span>Owner</span>
          <span>Projects</span>
          <span>Target</span>
          <span>Progress</span>
        </div>
        {ix.ws.initiatives.map((i) => (
          <InitiativeRow key={i.id} i={i} />
        ))}
      </div>
    </>
  );
}

function InitiativeRow({ i }: { i: Initiative }) {
  const ix = useIndex();
  const owner = i.ownerId ? ix.actor.get(i.ownerId) : undefined;
  return (
    <a
      className="trow"
      href={href(`/initiatives/${i.key}`)}
      onClick={(e) => onLink(e, `/initiatives/${i.key}`)}
      style={{ gridTemplateColumns: ICOLS, minHeight: 56 }}
    >
      <span className="name" style={{ alignItems: "flex-start", flexDirection: "column", gap: 2 }}>
        <span style={{ display: "flex", gap: 10, alignItems: "center" }}>
          <span className="pj-glyph">
            <I.initiative size={12} />
          </span>
          {i.name}
        </span>
        <span className="dim" style={{ fontWeight: 400, paddingLeft: 28, maxWidth: 520 }}>
          {i.body}
        </span>
      </span>
      <HealthBadge health={i.health} />
      <span className="dim" style={{ display: "flex", gap: 6, alignItems: "center" }}>
        <Avatar actor={owner} />
        {owner?.name}
      </span>
      <span className="dim mono">{i.projectIds.length}</span>
      <span className="dim mono" style={{ fontSize: 11 }}>
        {fmtDate(i.targetOn)}
      </span>
      <span style={{ display: "flex", gap: 8, alignItems: "center" }}>
        <Meter ratio={ratio(i.rollup)} started={startedRatio(i.rollup)} width={90} />
        <Pct r={i.rollup} />
      </span>
    </a>
  );
}

export function InitiativePage({ initiativeKey }: { initiativeKey: string }) {
  const ix = useIndex();
  const i = ix.ws.initiatives.find((x) => x.key.toLowerCase() === initiativeKey.toLowerCase());
  if (!i) return <Empty title="No such initiative" />;
  const owner = i.ownerId ? ix.actor.get(i.ownerId) : undefined;
  const projects = i.projectIds.map((id) => ix.project.get(id)).filter((p): p is Project => !!p);
  const r = i.rollup;
  return (
    <>
      <Bar crumbs={[{ label: "Initiatives", path: "/initiatives" }, { label: i.name }]} icon={<I.initiative size={15} />} />
      <div className="content">
        <div className="page">
          <div style={{ display: "flex", gap: 10, alignItems: "center" }}>
            <span className="due">{i.key}</span>
            <HealthBadge health={i.health} />
          </div>
          <h1 className="page-title" style={{ marginTop: 10 }}>
            {i.name}
          </h1>
          <p className="page-lead">{i.body}</p>
          <div className="facts">
            <Fact k="Owner">
              <Avatar actor={owner} />
              {owner?.name}
            </Fact>
            <Fact k="Target">
              <span className="mono" style={{ fontSize: 12 }}>
                {fmtDate(i.targetOn, true)}
              </span>
            </Fact>
            <Fact k="Projects">
              <span className="big-num">{projects.length}</span>
            </Fact>
            <Fact k="Rollup">
              <span className="big-num">{Math.round(ratio(r) * 100)}%</span>
              <Meter ratio={ratio(r)} started={startedRatio(r)} width={80} />
            </Fact>
            <Fact k="Scope">
              <span className="mono" style={{ fontSize: 12 }}>
                {r ? `${r.completed}/${r.issues - r.canceled} issues · ${r.points_completed}/${r.points - r.points_canceled} pts` : "-"}
              </span>
            </Fact>
          </div>
          <div className="section">
            <div className="section-head">
              <h2>Projects</h2>
              <span className="n">{projects.length}</span>
            </div>
          </div>
        </div>
        <div className="table-rows" style={{ maxWidth: 1120, margin: "-20px auto 0", padding: "0 clamp(20px,4vw,48px)" }}>
          {projects.map((p) => (
            <ProjectRow key={p.id} p={p} depth={p.parentId && i.projectIds.includes(p.parentId) ? 1 : 0} />
          ))}
        </div>
        <div className="page" style={{ paddingTop: 32 }}>
          <Updates targetId={i.id} />
        </div>
      </div>
    </>
  );
}

const DAY = 86_400_000;

export function Roadmap() {
  const ix = useIndex();
  const scroller = useRef<HTMLDivElement>(null);
  const [zoom, setZoom] = useState<"weeks" | "months">("weeks");
  const px = zoom === "weeks" ? 24 : 8;
  const projects = ix.ws.projects.filter((p) => p.startOn || p.targetOn);
  const starts = projects.map((p) => Date.parse(p.startOn ?? p.targetOn!));
  const ends = projects.map((p) => Date.parse(p.targetOn ?? p.startOn!));
  const t0 = Math.min(now() - 21 * DAY, ...starts) - 7 * DAY;
  const t1 = Math.max(now() + 60 * DAY, ...ends) + 14 * DAY;
  const x = (ms: number) => ((ms - t0) / DAY) * px;
  const width = x(t1);
  const lines: ({ kind: "init"; label: string; health: Health | null; key: string } | { kind: "proj"; p: Project; child: boolean })[] = [];
  const seen = new Set<string>();
  for (const i of ix.ws.initiatives) {
    lines.push({ kind: "init", label: i.name, health: i.health, key: i.key });
    for (const id of i.projectIds) {
      const p = ix.project.get(id);
      if (!p || seen.has(p.id)) continue;
      seen.add(p.id);
      lines.push({ kind: "proj", p, child: !!p.parentId && i.projectIds.includes(p.parentId) });
    }
  }
  const rest = projects.filter((p) => !seen.has(p.id));
  if (rest.length) lines.push({ kind: "init", label: "Not in an initiative", health: null, key: "" });
  for (const p of rest) lines.push({ kind: "proj", p, child: false });
  const months: { at: number; label: string }[] = [];
  for (let d = new Date(t0); d.getTime() < t1; d = new Date(Date.UTC(d.getUTCFullYear(), d.getUTCMonth() + 1, 1))) {
    const first = Date.UTC(d.getUTCFullYear(), d.getUTCMonth(), 1);
    if (first >= t0) months.push({ at: first, label: d.toLocaleString("en", { month: "long", year: "numeric", timeZone: "UTC" }) });
  }
  const weeks: number[] = [];
  const firstMonday = t0 + ((8 - new Date(t0).getUTCDay()) % 7) * DAY;
  for (let w = firstMonday; w < t1; w += 7 * DAY) weeks.push(w);
  return (
    <>
      <Bar crumbs={[{ label: "Roadmap" }]} icon={<I.roadmap size={15} />}>
        <span className="seg">
          <button type="button" aria-pressed={zoom === "weeks"} onClick={() => setZoom("weeks")}>
            Weeks
          </button>
          <button type="button" aria-pressed={zoom === "months"} onClick={() => setZoom("months")}>
            Months
          </button>
        </span>
        <button
          type="button"
          className="btn small"
          onClick={() => {
            if (scroller.current) scroller.current.scrollLeft = x(now()) - 120;
          }}
        >
          Today
        </button>
      </Bar>
      <div
        className="content"
        ref={(el) => {
          scroller.current = el;
          if (el && !el.dataset.placed) {
            el.dataset.placed = "1";
            el.scrollLeft = x(now()) - 360;
          }
        }}
      >
        <div className="tl" style={{ width: 260 + width }}>
          <div className="tl-names">
            <div className="hd" />
            {lines.map((l, k) =>
              l.kind === "init" ? (
                <div key={`i${k}`} className="tl-name" style={{ background: "var(--surface)", fontSize: 12 }}>
                  <I.initiative size={13} />
                  <span>{l.label}</span>
                  {l.health && <HealthBadge health={l.health} />}
                </div>
              ) : (
                <a
                  key={l.p.id}
                  className={`tl-name${l.child ? " child" : ""}`}
                  href={href(`/project/${l.p.key}`)}
                  onClick={(e) => onLink(e, `/project/${l.p.key}`)}
                >
                  <span className="pj-glyph">
                    <I.project size={11} />
                  </span>
                  <span>{l.p.name}</span>
                </a>
              ),
            )}
          </div>
          <div className="tl-grid" style={{ width }}>
            <div className="hd">
              {months.map((m) => (
                <span key={m.at} className="tl-month" style={{ left: x(m.at) }}>
                  {m.label}
                </span>
              ))}
              {zoom === "weeks" &&
                weeks.map((w) => (
                  <span key={w} className="tl-week" style={{ left: x(w) }}>
                    {new Date(w).getUTCDate()}
                  </span>
                ))}
            </div>
            {weeks.map((w) => (
              <span key={w} className="tl-line" style={{ left: x(w) }} />
            ))}
            <span className="tl-today" style={{ left: x(Date.parse(`${today()}T12:00:00Z`)) }} title="Today" />
            {lines.map((l, k) => {
              if (l.kind === "init") return <div key={`g${k}`} className="tl-row" style={{ background: "var(--surface)" }} />;
              const p = l.p;
              const s = Date.parse(p.startOn ?? p.targetOn!);
              const e = Date.parse(p.targetOn ?? p.startOn!) + DAY;
              const lead = p.leadId ? ix.actor.get(p.leadId) : undefined;
              const agent = p.agentId ? ix.actor.get(p.agentId) : undefined;
              const ms = ix.ws.milestones.filter((m) => m.projectId === p.id && m.targetOn);
              return (
                <div key={p.id} className="tl-row">
                  <a
                    className={`tl-bar ${p.health ?? ""}`}
                    href={href(`/project/${p.key}`)}
                    onClick={(ev) => onLink(ev, `/project/${p.key}`)}
                    style={{ left: x(s), width: Math.max(28, x(e) - x(s)) }}
                    title={`${p.name}: ${fmtDate(p.startOn)} to ${fmtDate(p.targetOn)}`}
                  >
                    <span className="fill" style={{ width: `${ratio(p.rollup) * 100}%` }} />
                    <Avatar actor={lead} />
                    {agent && <AgentAvatar actor={agent} />}
                    <span>{p.name}</span>
                    <span className="mono" style={{ color: "var(--dim)" }}>
                      {Math.round(ratio(p.rollup) * 100)}%
                    </span>
                  </a>
                  {ms.map((m) => (
                    <span key={m.id} className="tl-ms" style={{ left: x(Date.parse(m.targetOn!) + DAY / 2) }} title={`${m.name}, ${fmtDate(m.targetOn)}`} />
                  ))}
                </div>
              );
            })}
          </div>
        </div>
      </div>
    </>
  );
}
