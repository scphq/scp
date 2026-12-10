import { useMemo, useState } from "react";
import { group, progress } from "../data/query";
import { useIndex } from "../data/store";
import type { Cycle } from "../data/types";
import { I } from "../ui/icons";
import { fmtDate, Meter, now } from "../ui/kit";
import { IssueList } from "../ui/list";
import { Bar } from "../ui/shell";
import { Empty } from "./issues";

const DAY = 86_400_000;

/** scope against completed, day by day, with the even-pace line for reference */
function Burnup({ c }: { c: Cycle }) {
  const h = c.rollup?.history ?? [];
  const days = Math.max(1, Math.round((Date.parse(c.endsOn) - Date.parse(c.startsOn)) / DAY) + 1);
  const max = Math.max(1, ...h.map((r) => r.points), c.rollup?.points ?? 0);
  const W = 220;
  const H = 72;
  const x = (d: number) => (d / (days - 1)) * W;
  const y = (v: number) => H - 4 - (v / max) * (H - 8);
  const done = h.map((r, d) => `${x(d)},${y(r.points_completed)}`).join(" ");
  const scope = h.map((r, d) => `${x(d)},${y(r.points)}`).join(" ");
  const last = h.length - 1;
  return (
    <svg className="burn" viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label="Cycle burn-up">
      <line className="ideal" x1="0" y1={y(0)} x2={W} y2={y(h[0]?.points ?? max)} />
      {h.length > 1 && <polyline className="scope" points={scope} />}
      {h.length > 1 && <polygon className="done" points={`0,${y(0)} ${done} ${x(last)},${y(0)}`} />}
    </svg>
  );
}

export function Cycles({ slug }: { slug: string }) {
  const ix = useIndex();
  const space = ix.ws.spaces.find((s) => s.slug === slug);
  const cycles = ix.ws.cycles.filter((c) => c.spaceId === space?.id).sort((a, b) => b.number - a.number);
  const current = cycles.find((c) => c.status === "current");
  const [open, setOpen] = useState<string | null>(null);
  const shown = cycles.find((c) => c.id === open) ?? current ?? cycles[0];
  const issues = useMemo(() => ix.ws.issues.filter((i) => i.cycleId === shown?.id), [ix, shown]);
  const groups = useMemo(() => group(ix, issues, "state", space?.id), [ix, issues, space]);
  if (!space) return <Empty title="No such space" />;
  if (!shown) return <Empty title="No cycles">Set cycle settings on the space to start them.</Empty>;
  const pr = progress(ix, issues);
  const left = Math.max(0, Math.ceil((Date.parse(shown.endsOn) + DAY - now()) / DAY));
  return (
    <>
      <Bar crumbs={[{ label: space.name, path: `/s/${slug}` }, { label: "Cycles" }]} icon={<I.cycle size={15} />}>
        <span className="seg">
          {cycles
            .slice()
            .reverse()
            .map((c) => (
              <button key={c.id} type="button" aria-pressed={c.id === shown.id} onClick={() => setOpen(c.id)}>
                {c.number}
                {c.status === "current" ? " · now" : ""}
              </button>
            ))}
        </span>
      </Bar>
      <div style={{ padding: "16px 20px 0" }}>
        <div className={`cycle-card${shown.status === "current" ? " current" : ""}`}>
          <div>
            <div style={{ display: "flex", gap: 10, alignItems: "baseline" }}>
              <h1 className="page-title" style={{ fontSize: 20 }}>
                Cycle {shown.number}
              </h1>
              <span className="due">
                {fmtDate(shown.startsOn)} to {fmtDate(shown.endsOn)} · {shown.status === "current" ? `${left} days left` : shown.status}
              </span>
            </div>
            <div className="dq-stats" style={{ marginTop: 14 }}>
              <div className="dq-stat">
                <b>{pr.total}</b>
                <span>scope, pts</span>
              </div>
              <div className="dq-stat">
                <b>{pr.started}</b>
                <span>started</span>
              </div>
              <div className="dq-stat">
                <b>{pr.done}</b>
                <span>completed</span>
              </div>
              <div className="dq-stat">
                <b>{Math.round(pr.ratio * 100)}%</b>
                <span>done</span>
              </div>
            </div>
            <div style={{ marginTop: 14 }}>
              <Meter ratio={pr.ratio} started={pr.total ? pr.started / pr.total : 0} width={420} />
            </div>
          </div>
          <div>
            <div className="aside-label">Burn-up</div>
            <Burnup c={shown} />
          </div>
        </div>
      </div>
      <IssueList groups={groups} empty={<Empty title="No issues in this cycle" />} />
    </>
  );
}
