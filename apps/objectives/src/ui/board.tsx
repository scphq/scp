import { memo, useEffect, useState } from "react";
import { categoryOf, type Group, type Index, stateOf } from "../data/query";
import type { IssuePatch } from "../data/source";
import { useIndex, useStore } from "../data/store";
import type { Grouping, Id, Issue, Priority } from "../data/types";
import { setUi, toast, ui, useUi } from "./app-state";
import { I, PriorityIcon, StatusIcon } from "./icons";
import { Due, LabelChip, Roles } from "./kit";
import { BlockedFlag } from "./list";
import { type ListController, registerList } from "./list-registry";
import { openPicker } from "./picker";
import { navigate, setParam } from "./router";

const PER_COLUMN = 150;

export const Card = memo(function Card({ issue, ix, focused, onDrag }: { issue: Issue; ix: Index; focused: boolean; onDrag(id: Id | null): void }) {
  const owner = issue.ownerId ? ix.actor.get(issue.ownerId) : undefined;
  const agent = issue.agentId ? ix.actor.get(issue.agentId) : undefined;
  const labels = issue.labelIds.map((l) => ix.ws.labels.find((x) => x.id === l)).filter((l) => !!l);
  const done = ["completed", "canceled"].includes(categoryOf(ix, issue));
  const [dragging, setDragging] = useState(false);
  return (
    <div
      className={`card${dragging ? " dragging" : ""}`}
      draggable
      data-focus={focused}
      id={`card-${issue.id}`}
      role="listitem"
      tabIndex={-1}
      onDragStart={(e) => {
        e.dataTransfer.setData("text/plain", issue.id);
        e.dataTransfer.effectAllowed = "move";
        setDragging(true);
        onDrag(issue.id);
      }}
      onDragEnd={() => {
        setDragging(false);
        onDrag(null);
      }}
      onMouseEnter={() => ui().focus !== issue.id && setUi({ focus: issue.id })}
      onClick={() => navigate(`?peek=${issue.key}`)}
    >
      <div className="card-top">
        <span>{issue.key}</span>
        {issue.blocked && <BlockedFlag issue={issue} ix={ix} small />}
        <Roles owner={owner} agent={agent} names={false} />
      </div>
      <div className="card-title" style={done ? { color: "var(--dim)" } : undefined}>
        {issue.title}
      </div>
      <div className="card-meta">
        <button
          type="button"
          className="chip"
          style={{ height: 20, padding: "0 5px" }}
          aria-label="Priority"
          onClick={(e) => {
            e.stopPropagation();
            openPicker("priority", [issue.id], e.currentTarget);
          }}
        >
          <PriorityIcon p={issue.priority} size={12} />
        </button>
        {labels.map((l) => (
          <LabelChip key={l.id} label={l} />
        ))}
        <Due day={issue.due} done={done} />
        {issue.estimate !== null && <span className="est">{issue.estimate}</span>}
      </div>
      {agent && (
        <div className="agent-line">
          <span className="mono" style={{ color: "var(--ink)" }}>
            {agent.name}
          </span>
          <span className="note">{agent.status ? agent.status.note : (agent.presence ?? "")}</span>
        </div>
      )}
    </div>
  );
});

function patchFor(by: Grouping, value: Group["value"]): IssuePatch | null {
  switch (by) {
    case "state":
      return { stateId: String(value) };
    case "priority":
      return { priority: Number(value) as Priority };
    case "owner":
      return { ownerId: value === null ? null : String(value) };
    case "agent":
      return { agentId: value === null ? null : String(value) };
    case "project":
      return { projectId: value === null ? null : String(value) };
    case "cycle":
      return { cycleId: value === null ? null : String(value) };
    default:
      return null;
  }
}

/** columns by the grouping; dragging a card writes the column's value and its rank among its neighbours */
export function Board({ groups, by }: { groups: Group[]; by: Grouping }) {
  const ix = useIndex();
  const store = useStore();
  const focus = useUi((s) => s.focus);
  const [drag, setDrag] = useState<Id | null>(null);
  const [over, setOver] = useState<string | null>(null);
  const [more, setMore] = useState<Set<string>>(new Set());

  useEffect(() => {
    const flat = groups.flatMap((g) => g.issues.slice(0, more.has(g.key) ? undefined : PER_COLUMN));
    const c: ListController = {
      move(delta) {
        const k = flat.findIndex((i) => i.id === ui().focus);
        const next = flat[Math.max(0, Math.min(flat.length - 1, k < 0 ? 0 : k + delta))];
        if (!next) return;
        setUi({ focus: next.id });
        document.getElementById(`card-${next.id}`)?.scrollIntoView({ block: "nearest", inline: "nearest" });
        if (new URLSearchParams(location.search).has("peek")) setParam("peek", next.key);
      },
      toggle() {
        const f = ui().focus;
        if (!f) return;
        const s = new Set(ui().selection);
        if (s.has(f)) s.delete(f);
        else s.add(f);
        setUi({ selection: [...s] });
      },
      open() {
        const f = ui().focus && ix.issue.get(ui().focus!);
        if (f) navigate(`/issue/${f.key}`);
      },
      peek() {
        const f = ui().focus && ix.issue.get(ui().focus!);
        if (f) setParam("peek", new URLSearchParams(location.search).get("peek") === f.key ? null : f.key);
      },
      ids: () => flat.map((i) => i.id),
    };
    return registerList(c);
  }, [groups, ix, more]);

  const drop = (g: Group, beforeId: Id | null) => {
    const id = drag;
    setOver(null);
    if (!id) return;
    const patch = patchFor(by, g.value);
    if (!patch) {
      toast(`Cannot move by ${by}`);
      return;
    }
    const list = g.issues.filter((i) => i.id !== id);
    const at = beforeId ? list.findIndex((i) => i.id === beforeId) : list.length;
    const before = list[at]?.id;
    const after = list[at - 1]?.id;
    const rank = before || after ? { ...(before ? { before } : {}), ...(after ? { after } : {}) } : undefined;
    void store.mutate({ op: "issue.update", ids: [id], patch: { ...patch, ...(rank ? { rank } : {}) } }).catch((e: Error) => toast(e.message));
  };

  return (
    <div className="board" role="list" aria-label="Board">
      {groups.map((g) => {
        const shown = more.has(g.key) ? g.issues : g.issues.slice(0, PER_COLUMN);
        const first = g.issues[0];
        const st =
          typeof g.value === "string" ? (first && g.value === first.stateId ? stateOf(ix, first) : ix.ws.states.find((s) => s.id === g.value)) : undefined;
        return (
          <section className="col" key={g.key} aria-label={`${g.label}, ${g.issues.length} issues`}>
            <div className="col-head">
              {by === "state" && <StatusIcon state={st} />}
              {by === "priority" && <PriorityIcon p={g.value as Priority} />}
              <span>{g.label}</span>
              <span className="n">{g.issues.length}</span>
              {by === "state" && (
                <button
                  type="button"
                  className="icon-btn"
                  style={{ marginLeft: "auto", width: 22, height: 22 }}
                  aria-label={`New issue in ${g.label}`}
                  onClick={() => setUi({ create: { open: true, stateId: String(g.value) } })}
                >
                  <I.plus size={13} />
                </button>
              )}
            </div>
            <div
              className={`col-body${over === g.key ? " drop" : ""}`}
              role="list"
              onDragOver={(e) => {
                e.preventDefault();
                if (over !== g.key) setOver(g.key);
              }}
              onDragLeave={(e) => {
                if (!e.currentTarget.contains(e.relatedTarget as Node)) setOver(null);
              }}
              onDrop={(e) => {
                e.preventDefault();
                const card = (e.target as HTMLElement).closest(".card");
                drop(g, card ? card.id.slice(5) : null);
              }}
            >
              {shown.map((i) => (
                <Card key={i.id} issue={i} ix={ix} focused={focus === i.id} onDrag={setDrag} />
              ))}
              {shown.length < g.issues.length && (
                <button type="button" className="btn small" onClick={() => setMore((s) => new Set(s).add(g.key))}>
                  Show {g.issues.length - shown.length} more
                </button>
              )}
            </div>
          </section>
        );
      })}
    </div>
  );
}
