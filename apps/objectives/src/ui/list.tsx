import { memo, useCallback, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { categoryOf, type Group, type Index, stateOf } from "../data/query";
import { useIndex } from "../data/store";
import type { Id, Issue } from "../data/types";
import { setUi, ui, useUi } from "./app-state";
import { I, PriorityIcon, StatusIcon } from "./icons";
import { AgentAvatar, Avatar, ago, Due, LabelChip, Roles } from "./kit";
import { openPicker } from "./picker";
import { type ListController, registerList } from "./list-registry";
import { navigate, setParam } from "./router";

export const ROW = 36;
const OVERSCAN = 12;

type Row = { kind: "group"; group: Group; collapsed: boolean } | { kind: "issue"; issue: Issue; group: string };

export type { ListController };

export interface IssueRowProps {
  issue: Issue;
  ix: Index;
  focused: boolean;
  selected: boolean;
  showSpace?: boolean;
  onFocus(id: Id): void;
  onSelect(id: Id, range: boolean): void;
}

export const IssueRow = memo(function IssueRow({ issue, ix, focused, selected, onFocus, onSelect }: IssueRowProps) {
  const state = stateOf(ix, issue);
  const owner = issue.ownerId ? ix.actor.get(issue.ownerId) : undefined;
  const agent = issue.agentId ? ix.actor.get(issue.agentId) : undefined;
  const project = issue.projectId ? ix.project.get(issue.projectId) : undefined;
  const subs = ix.children.get(issue.id);
  const labels = issue.labelIds
    .slice(0, 2)
    .map((l) => ix.ws.labels.find((x) => x.id === l))
    .filter((l) => !!l);
  const done = ["completed", "canceled"].includes(categoryOf(ix, issue));
  const stop = (e: React.MouseEvent) => e.stopPropagation();
  return (
    <div
      className="row"
      role="option"
      id={`row-${issue.id}`}
      aria-selected={selected}
      data-focus={focused}
      onMouseDown={(e) => {
        if (e.shiftKey || e.metaKey || e.ctrlKey) {
          e.preventDefault();
          onSelect(issue.id, e.shiftKey);
        }
      }}
      onClick={(e) => {
        if (e.shiftKey || e.metaKey || e.ctrlKey) return;
        onFocus(issue.id);
        navigate(`?peek=${issue.key}`);
      }}
      onDoubleClick={() => navigate(`/issue/${issue.key}`)}
      onMouseEnter={() => onFocus(issue.id)}
    >
      <span
        className="check"
        role="checkbox"
        aria-checked={selected}
        aria-label={`Select ${issue.key}`}
        onClick={(e) => {
          stop(e);
          onSelect(issue.id, e.shiftKey);
        }}
      >
        {selected && <I.check size={10} />}
      </span>
      <button
        type="button"
        className="icon-btn"
        style={{ width: 20, height: 20 }}
        aria-label={`Priority: ${["none", "urgent", "high", "medium", "low"][issue.priority]}`}
        onClick={(e) => {
          stop(e);
          openPicker("priority", [issue.id], e.currentTarget);
        }}
      >
        <PriorityIcon p={issue.priority} />
      </button>
      <span className="key">{issue.key}</span>
      <button
        type="button"
        className="icon-btn"
        style={{ width: 20, height: 20 }}
        aria-label={`Status: ${state?.name}`}
        onClick={(e) => {
          stop(e);
          openPicker("state", [issue.id], e.currentTarget);
        }}
      >
        <StatusIcon state={state} />
      </button>
      <span className="title" style={done ? { color: "var(--dim)" } : undefined}>
        {issue.title}
      </span>
      {subs && (
        <span className="sub-n" title={`${subs.length} sub-issues`}>
          <I.sub size={12} />
          {subs.filter((s) => categoryOf(ix, s) === "completed").length}/{subs.length}
        </span>
      )}
      {issue.blocked && <BlockedFlag issue={issue} ix={ix} />}
      <span className="meta">
        {labels.map((l) => (
          <LabelChip key={l.id} label={l} />
        ))}
        {project && (
          <span className="proj">
            <I.project size={12} />
            {project.name}
          </span>
        )}
        <Due day={issue.due} done={done} />
        {issue.estimate !== null && <span className="est">{issue.estimate}</span>}
        <button
          type="button"
          className="icon-btn"
          style={{ width: "auto", height: 24, padding: "0 4px" }}
          aria-label={`Owner ${owner?.name ?? "none"}, agent ${agent?.name ?? "none"}`}
          onClick={(e) => {
            stop(e);
            openPicker(e.altKey ? "owner" : "agent", [issue.id], e.currentTarget);
          }}
        >
          <Roles owner={owner} agent={agent} />
        </button>
      </span>
      <span className="when" title={`Updated ${issue.updatedAt}`}>
        {ago(issue.updatedAt)}
      </span>
    </div>
  );
});

/** names the open item this one waits on; the Blocked state says the rest */
export function BlockedFlag({ issue, ix, small }: { issue: Issue; ix: Index; small?: boolean }) {
  const by = (issue.blockedBy ?? []).filter((k) => {
    const b = ix.byKey.get(k.toLowerCase());
    return !b || !["completed", "canceled"].includes(categoryOf(ix, b));
  });
  const text = by.length === 1 ? `Blocked by ${by[0]}` : by.length > 1 ? `Blocked by ${by.length}` : "Blocked";
  return (
    <span className="flag" style={small ? { height: 18 } : undefined} title={by.length ? `Blocked by ${by.join(", ")}` : "Blocked by an open item"}>
      <I.blocked size={small ? 10 : 11} />
      {text}
    </span>
  );
}

export interface IssueListProps {
  groups: Group[];
  empty?: React.ReactNode;
  /** the group to add a new issue to, from its header */
  onAdd?: ((group: Group) => void) | undefined;
}

/** a grouped, virtualised list: only the rows in view are in the DOM, so 10k issues scroll like 50 */
export function IssueList({ groups, empty, onAdd }: IssueListProps) {
  const ix = useIndex();
  const scroller = useRef<HTMLDivElement>(null);
  const [scroll, setScroll] = useState(0);
  const [height, setHeight] = useState(800);
  const [collapsed, setCollapsed] = useState<Set<string>>(new Set());
  const focus = useUi((s) => s.focus);
  const selection = useUi((s) => s.selection);
  const selected = useMemo(() => new Set(selection), [selection]);
  const anchor = useRef<Id | null>(null);

  const rows = useMemo(() => {
    const out: Row[] = [];
    const grouped = groups.length > 1 || groups[0]?.key !== "all";
    for (const g of groups) {
      if (g.issues.length === 0 && g.value === null) continue;
      const c = collapsed.has(g.key);
      if (grouped) out.push({ kind: "group", group: g, collapsed: c });
      if (!c) for (const i of g.issues) out.push({ kind: "issue", issue: i, group: g.key });
    }
    return out;
  }, [groups, collapsed]);
  const issueRows = useMemo(() => rows.flatMap((r, k) => (r.kind === "issue" ? [k] : [])), [rows]);
  const at = useMemo(() => new Map(rows.flatMap((r, k) => (r.kind === "issue" ? [[r.issue.id, k] as const] : []))), [rows]);

  useLayoutEffect(() => {
    const el = scroller.current;
    if (!el) return;
    setHeight(el.clientHeight);
    const ro = new ResizeObserver(() => setHeight(el.clientHeight));
    ro.observe(el);
    return () => ro.disconnect();
  }, []);

  const reveal = useCallback(
    (id: Id) => {
      const el = scroller.current;
      const k = at.get(id);
      if (!el || k === undefined) return;
      const top = k * ROW;
      if (top < el.scrollTop + ROW) el.scrollTop = Math.max(0, top - ROW);
      else if (top + ROW > el.scrollTop + el.clientHeight) el.scrollTop = top + ROW - el.clientHeight;
    },
    [at],
  );

  const onFocus = useCallback((id: Id) => {
    if (ui().focus !== id) setUi({ focus: id });
  }, []);
  const onSelect = useCallback(
    (id: Id, range: boolean) => {
      const cur = new Set(ui().selection);
      if (range && anchor.current && at.has(anchor.current)) {
        const ends = [at.get(anchor.current)!, at.get(id)!].sort((x, y) => x - y);
        const a = ends[0]!;
        const b = ends[1]!;
        for (let k = a; k <= b; k++) {
          const r = rows[k];
          if (r?.kind === "issue") cur.add(r.issue.id);
        }
      } else if (cur.has(id)) cur.delete(id);
      else cur.add(id);
      anchor.current = id;
      setUi({ selection: [...cur], focus: id });
    },
    [at, rows],
  );

  useEffect(() => {
    const c: ListController = {
      move(delta) {
        if (issueRows.length === 0) return;
        const cur = ui().focus ? at.get(ui().focus!) : undefined;
        const pos = cur === undefined ? (delta > 0 ? -1 : issueRows.length) : issueRows.indexOf(cur);
        const next = issueRows[Math.max(0, Math.min(issueRows.length - 1, pos + delta))]!;
        const r = rows[next] as Extract<Row, { kind: "issue" }>;
        setUi({ focus: r.issue.id });
        reveal(r.issue.id);
        if (new URLSearchParams(location.search).has("peek")) setParam("peek", r.issue.key);
      },
      toggle() {
        const f = ui().focus;
        if (f) onSelect(f, false);
      },
      open() {
        const f = ui().focus && ix.issue.get(ui().focus!);
        if (f) navigate(`/issue/${f.key}`);
      },
      peek() {
        const f = ui().focus && ix.issue.get(ui().focus!);
        if (!f) return;
        if (new URLSearchParams(location.search).get("peek") === f.key) setParam("peek", null);
        else setParam("peek", f.key);
      },
      ids: () => rows.flatMap((r) => (r.kind === "issue" ? [r.issue.id] : [])),
    };
    return registerList(c);
  }, [rows, issueRows, at, reveal, onSelect, ix]);

  if (issueRows.length === 0 && rows.every((r) => r.kind === "group" && r.group.issues.length === 0)) return <div className="content">{empty}</div>;

  const first = Math.max(0, Math.floor(scroll / ROW) - OVERSCAN);
  const last = Math.min(rows.length, Math.ceil((scroll + height) / ROW) + OVERSCAN);
  let current: Group | null = null;
  const top = rows[Math.floor(scroll / ROW)];
  if (top?.kind === "issue" && scroll > 0) current = groups.find((g) => g.key === top.group) ?? null;

  const header = (g: Group, c: boolean, sticky = false) => (
    <div
      className="group-head"
      role="presentation"
      key={sticky ? "sticky" : `g-${g.key}`}
      style={sticky ? { position: "sticky", marginBottom: -ROW } : undefined}
    >
      <button
        type="button"
        className="icon-btn"
        style={{ width: 18, height: 18, marginLeft: -4 }}
        aria-expanded={!c}
        aria-label={`${c ? "Expand" : "Collapse"} ${g.label}`}
        onClick={() =>
          setCollapsed((s) => {
            const n = new Set(s);
            if (n.has(g.key)) n.delete(g.key);
            else n.add(g.key);
            return n;
          })
        }
      >
        {c ? <I.chevron size={12} /> : <I.chevronDown size={12} />}
      </button>
      {groupIcon(ix, g)}
      <span>{g.label}</span>
      <span className="n">{g.issues.length}</span>
      {onAdd && (
        <button type="button" className="icon-btn add" style={{ width: 22, height: 22 }} aria-label={`New issue in ${g.label}`} onClick={() => onAdd(g)}>
          <I.plus size={13} />
        </button>
      )}
    </div>
  );

  return (
    <div
      className={`content${selection.length ? " selecting" : ""}`}
      ref={scroller}
      onScroll={(e) => setScroll(e.currentTarget.scrollTop)}
      role="listbox"
      aria-label="Issues"
      aria-multiselectable="true"
      tabIndex={0}
      aria-activedescendant={focus && at.has(focus) && at.get(focus)! >= first && at.get(focus)! < last ? `row-${focus}` : undefined}
    >
      {current && header(current, false, true)}
      <div className="list" style={{ height: rows.length * ROW }}>
        <div style={{ transform: `translateY(${first * ROW}px)` }}>
          {rows
            .slice(first, last)
            .map((r) =>
              r.kind === "group" ? (
                header(r.group, r.collapsed)
              ) : (
                <IssueRow
                  key={r.issue.id}
                  issue={r.issue}
                  ix={ix}
                  focused={focus === r.issue.id}
                  selected={selected.has(r.issue.id)}
                  onFocus={onFocus}
                  onSelect={onSelect}
                />
              ),
            )}
        </div>
      </div>
    </div>
  );
}

function groupIcon(ix: Index, g: Group) {
  const first = g.issues[0];
  if (typeof g.value === "number") return <PriorityIcon p={g.value as 0 | 1 | 2 | 3 | 4} />;
  if (first && g.value === first.stateId) return <StatusIcon state={stateOf(ix, first)} />;
  const st = ix.ws.states.find((s) => s.id === g.value);
  if (st) return <StatusIcon state={st} />;
  const a = g.value ? ix.actor.get(String(g.value)) : undefined;
  if (a) return a.kind === "agent" ? <AgentAvatar actor={a} /> : <Avatar actor={a} />;
  return null;
}
