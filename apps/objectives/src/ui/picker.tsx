import { type ReactNode, useEffect, useLayoutEffect, useMemo, useRef, useState } from "react";
import { categoryOf, CATEGORY_ORDER, fuzzy, OPEN, PRIORITY_NAMES, stateOf } from "../data/query";
import type { IssuePatch } from "../data/source";
import { useIndex, useStore } from "../data/store";
import type { Id, Issue, Priority } from "../data/types";
import { type PickerRequest, setUi, toast, useUi } from "./app-state";
import { I, PriorityIcon, StatusIcon } from "./icons";
import { AgentAvatar, Avatar, fmtDate, now, presenceLabel, today, trapTab } from "./kit";

/** options rendered at once; typing searches all of them */
const MAX_SHOWN = 200;

export interface Option {
  key: string;
  label: string;
  icon?: ReactNode;
  hint?: string;
  sub?: string;
  selected?: boolean;
  /** a heading row above this option */
  group?: string;
  /** kept when the query matches none, like a typed date */
  always?: boolean;
}

export interface PickerProps {
  options: Option[];
  placeholder: string;
  multi?: boolean;
  onPick(key: string, query: string): void;
  onClose(): void;
  anchor?: PickerRequest["anchor"] | undefined;
  title?: string;
  width?: number;
  /** number keys pick the nth option while the query is empty */
  numbers?: boolean;
}

/** a keyboard-first list popover: type to filter, arrows to move, Enter to pick, Esc to close */
export function Picker({ options, placeholder, multi, onPick, onClose, anchor, title, width = 280, numbers }: PickerProps) {
  const [q, setQ] = useState("");
  const [active, setActive] = useState(0);
  const ref = useRef<HTMLDivElement>(null);
  const input = useRef<HTMLInputElement>(null);
  const [pos, setPos] = useState<{ left: number; top: number } | null>(null);
  const shown = useMemo(() => {
    if (!q) return options.slice(0, MAX_SHOWN);
    return options
      .map((o) => [Math.max(fuzzy(o.label, q), o.sub ? fuzzy(o.sub, q) * 0.5 : 0), o] as const)
      .filter(([s, o]) => s > 0 || o.always)
      .sort((a, b) => b[0] - a[0])
      .slice(0, MAX_SHOWN)
      .map(([, o]) => o);
  }, [q, options]);

  useEffect(() => setActive(0), [q]);
  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    input.current?.focus();
    return () => prev?.focus?.();
  }, []);
  useLayoutEffect(() => {
    if (!anchor || !ref.current) return;
    const h = ref.current.offsetHeight;
    const left = Math.min(anchor.x, window.innerWidth - width - 8);
    const below = anchor.y + anchor.h + 4;
    setPos({ left: Math.max(8, left), top: below + h > window.innerHeight - 8 ? Math.max(8, anchor.y - h - 4) : below });
  }, [anchor, width, shown.length]);
  useEffect(() => {
    const down = (e: MouseEvent) => {
      if (ref.current && !ref.current.contains(e.target as Node)) onClose();
    };
    document.addEventListener("mousedown", down);
    return () => document.removeEventListener("mousedown", down);
  }, [onClose]);
  useEffect(() => {
    ref.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [active]);

  const pick = (o: Option | undefined) => {
    if (!o) return;
    onPick(o.key, q);
    if (!multi) onClose();
  };
  const onKey = (e: React.KeyboardEvent<HTMLElement>) => {
    e.stopPropagation();
    trapTab(e);
    if (e.key === "ArrowDown" || (e.key === "n" && e.ctrlKey)) {
      e.preventDefault();
      setActive((a) => Math.min(shown.length - 1, a + 1));
    } else if (e.key === "ArrowUp" || (e.key === "p" && e.ctrlKey)) {
      e.preventDefault();
      setActive((a) => Math.max(0, a - 1));
    } else if (e.key === "Enter") {
      e.preventDefault();
      pick(shown[active]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      onClose();
    } else if (numbers && !q && /^[0-9]$/.test(e.key)) {
      const o = shown.find((x) => x.hint === e.key);
      if (o) {
        e.preventDefault();
        pick(o);
      }
    }
  };

  const centred = !anchor;
  const box = (
    <div
      ref={ref}
      className={centred ? "palette" : "pop"}
      style={centred ? undefined : { width, left: pos?.left ?? -9999, top: pos?.top ?? -9999 }}
      role="dialog"
      aria-label={title ?? placeholder}
      onKeyDown={onKey}
    >
      {centred && title && (
        <div className="palette-ctx">
          <span className="chip">{title}</span>
        </div>
      )}
      <input
        ref={input}
        className={centred ? undefined : "pop-input"}
        value={q}
        onChange={(e) => setQ(e.target.value)}
        placeholder={placeholder}
        role="combobox"
        aria-expanded="true"
        aria-controls="picker-list"
        aria-activedescendant={shown[active] ? `opt-${shown[active]!.key}` : undefined}
      />
      <div className="pop-list" id="picker-list" role="listbox" aria-multiselectable={multi || undefined}>
        {shown.length === 0 && <div className="opt">No matches</div>}
        {shown.map((o, k) => (
          <div key={o.key}>
            {o.group && (k === 0 || shown[k - 1]!.group !== o.group) && <div className="opt-head">{o.group}</div>}
            <button
              type="button"
              id={`opt-${o.key}`}
              className="opt"
              role="option"
              aria-selected={!!o.selected}
              data-active={k === active}
              data-index={k}
              onMouseMove={() => setActive(k)}
              onClick={() => pick(o)}
            >
              {multi && (
                <span
                  className="check"
                  style={{ opacity: 1, ...(o.selected ? { background: "var(--acc)", borderColor: "var(--acc)", color: "var(--acc-fg)" } : {}) }}
                >
                  {o.selected && <I.check size={10} />}
                </span>
              )}
              {o.icon}
              <span className="opt-label">
                {o.label}
                {o.sub && <span className="opt-hint"> {o.sub}</span>}
              </span>
              {!multi && o.selected && <I.check size={14} className="tick" />}
              {o.hint && <span className="opt-hint">{o.hint}</span>}
            </button>
          </div>
        ))}
      </div>
    </div>
  );
  return centred ? (
    <>
      <div className="scrim" onMouseDown={onClose} />
      {box}
    </>
  ) : (
    box
  );
}

function addDays(n: number): string {
  return new Date(Date.parse(today()) + n * 86_400_000).toISOString().slice(0, 10);
}

export function dueFromText(q: string): string | null {
  const s = q.trim().toLowerCase();
  if (/^\d{4}-\d{2}-\d{2}$/.test(s)) return s;
  const m = /^\+?(\d+)\s*([dw])$/.exec(s);
  if (m) return addDays(Number(m[1]) * (m[2] === "w" ? 7 : 1));
  return null;
}

const TITLES: Record<PickerRequest["kind"], [string, string]> = {
  state: ["Change status", "Status..."],
  priority: ["Set priority", "Priority..."],
  owner: ["Set owner", "Owner (a person)..."],
  agent: ["Set agent", "Agent working on it..."],
  labels: ["Labels", "Labels..."],
  due: ["Due date", "Due date, or a date like 2026-12-24 or +3d"],
  estimate: ["Estimate", "Estimate..."],
  project: ["Move to project", "Project..."],
  cycle: ["Move to cycle", "Cycle..."],
  milestone: ["Milestone", "Milestone..."],
  relation: ["Add relation", "Find an issue..."],
  parent: ["Set parent issue", "Find an issue..."],
};

/** renders the open picker from the UI state and writes its choice */
export function PickerHost() {
  const req = useUi((s) => s.picker);
  const ix = useIndex();
  const store = useStore();
  if (!req) return null;
  const issues = req.ids.map((id) => ix.issue.get(id)).filter((x): x is Issue => !!x);
  if (issues.length === 0) return null;
  const first = issues[0]!;
  const all = <T,>(f: (i: Issue) => T): T | undefined => (issues.every((i) => f(i) === f(first)) ? f(first) : undefined);
  const close = () => setUi({ picker: null });
  const write = (patch: IssuePatch, what: string) => {
    void store.mutate({ op: "issue.update", ids: req.ids, patch }).catch((e: Error) => toast(e.message));
    toast(`${what}${issues.length > 1 ? ` on ${issues.length} issues` : ""}`);
  };
  let options: Option[] = [];
  let onPick: (key: string, q: string) => void = () => {};
  let numbers = false;
  let multi = false;
  const space = first.spaceId;

  switch (req.kind) {
    case "state": {
      const states = ix.ws.states
        .filter((s) => s.spaceId === space)
        .sort((a, b) => CATEGORY_ORDER.indexOf(a.category) - CATEGORY_ORDER.indexOf(b.category) || a.position - b.position);
      const cur = all((i) => i.stateId);
      options = states.map((s, k) => ({ key: s.id, label: s.name, icon: <StatusIcon state={s} />, hint: String(k + 1), selected: s.id === cur }));
      numbers = true;
      onPick = (key) => write({ stateId: key }, `Status: ${states.find((s) => s.id === key)?.name}`);
      break;
    }
    case "priority": {
      const cur = all((i) => i.priority);
      options = ([0, 1, 2, 3, 4] as Priority[]).map((p) => ({
        key: String(p),
        label: PRIORITY_NAMES[p],
        icon: <PriorityIcon p={p} />,
        hint: String(p),
        selected: p === cur,
      }));
      numbers = true;
      onPick = (key) => write({ priority: Number(key) as Priority }, `Priority: ${PRIORITY_NAMES[Number(key) as Priority]}`);
      break;
    }
    case "owner": {
      const cur = all((i) => i.ownerId);
      const humans = ix.ws.actors
        .filter((a) => a.kind === "human")
        .sort((a, b) => (a.id === ix.ws.me ? -1 : b.id === ix.ws.me ? 1 : a.name.localeCompare(b.name)));
      options = [
        { key: "none", label: "No owner", icon: <Avatar actor={undefined} />, selected: cur === null, hint: "0" },
        ...humans.map((a, k) => ({
          key: a.id,
          label: a.id === ix.ws.me ? `${a.name} (you)` : a.name,
          icon: <Avatar actor={a} />,
          selected: a.id === cur,
          hint: String(k + 1),
        })),
      ];
      numbers = true;
      onPick = (key) => write({ ownerId: key === "none" ? null : key }, key === "none" ? "Owner cleared" : `Owner: ${ix.actor.get(key)?.name}`);
      break;
    }
    case "agent": {
      const cur = all((i) => i.agentId);
      const rank = { online: 0, idle: 1, hibernated: 2, offline: 3 };
      const agents = ix.ws.actors
        .filter((a) => a.kind === "agent")
        .sort((a, b) => rank[a.presence ?? "offline"] - rank[b.presence ?? "offline"] || a.name.localeCompare(b.name));
      options = [
        { key: "none", label: "No agent", icon: <AgentAvatar actor={undefined} />, selected: cur === null },
        ...agents.map((a) => ({
          key: a.id,
          label: a.name,
          sub: presenceLabel(a),
          icon: <AgentAvatar actor={a} />,
          selected: a.id === cur,
          group: a.presence === "online" || a.presence === "idle" ? "Live" : "Away",
        })),
      ];
      options[0]!.group = "Live";
      onPick = (key) => write({ agentId: key === "none" ? null : key }, key === "none" ? "Agent cleared" : `Agent: ${ix.actor.get(key)?.name}`);
      break;
    }
    case "labels": {
      multi = true;
      const labels = ix.ws.labels.filter((l) => l.spaceId === space);
      options = labels.map((l) => ({
        key: l.id,
        label: l.name,
        icon: <span className="swatch" style={{ "--c": l.color } as React.CSSProperties} />,
        selected: issues.every((i) => i.labelIds.includes(l.id)),
      }));
      onPick = (key) => {
        const on = !issues.every((i) => i.labelIds.includes(key));
        for (const i of issues) {
          const next = on ? [...new Set([...i.labelIds, key])] : i.labelIds.filter((x) => x !== key);
          void store.mutate({ op: "issue.update", ids: [i.id], patch: { labelIds: next } });
        }
      };
      break;
    }
    case "due": {
      const end = 5 - new Date(now()).getUTCDay();
      const days: [string, number][] = [
        ["Today", 0],
        ["Tomorrow", 1],
        ["End of this week", end <= 0 ? end + 7 : end],
        ["In one week", 7],
        ["In two weeks", 14],
        ["In a month", 30],
      ];
      options = [
        ...days.map(([label, n]) => ({ key: addDays(n), label, hint: fmtDate(addDays(n)), icon: <I.calendar size={14} /> })),
        { key: "none", label: "No due date", icon: <I.close size={14} /> },
        { key: "typed", label: "Custom date", sub: "type it above", icon: <I.calendar size={14} />, always: true },
      ];
      onPick = (key, q) => {
        if (key === "typed") {
          const d = dueFromText(q);
          if (d) write({ due: d }, `Due ${fmtDate(d)}`);
          else toast("Type a date like 2026-12-24 or +3d");
          return;
        }
        write({ due: key === "none" ? null : key }, key === "none" ? "Due date cleared" : `Due ${fmtDate(key)}`);
      };
      break;
    }
    case "estimate": {
      const cur = all((i) => i.estimate);
      options = [
        { key: "none", label: "No estimate", selected: cur === null, hint: "0" },
        ...[1, 2, 3, 5, 8, 13].map((n, k) => ({
          key: String(n),
          label: `${n} point${n > 1 ? "s" : ""}`,
          icon: <span className="est">{n}</span>,
          selected: n === cur,
          hint: String(k + 1),
        })),
      ];
      numbers = true;
      onPick = (key) => write({ estimate: key === "none" ? null : Number(key) }, key === "none" ? "Estimate cleared" : `Estimate: ${key}`);
      break;
    }
    case "project": {
      const cur = all((i) => i.projectId);
      const projects = ix.ws.projects.filter((p) => p.spaceId === space && !["completed", "canceled"].includes(p.status));
      options = [
        { key: "none", label: "No project", icon: <I.project size={14} />, selected: cur === null },
        ...projects.map((p) => ({ key: p.id, label: p.name, icon: <I.project size={14} />, selected: p.id === cur })),
      ];
      onPick = (key) =>
        write({ projectId: key === "none" ? null : key, milestoneId: null }, key === "none" ? "Removed from project" : `Project: ${ix.project.get(key)?.name}`);
      break;
    }
    case "cycle": {
      const cur = all((i) => i.cycleId);
      const cycles = ix.ws.cycles.filter((c) => c.spaceId === space && c.status !== "past");
      options = [
        { key: "none", label: "No cycle", icon: <I.cycle size={14} />, selected: cur === null },
        ...cycles.map((c) => ({
          key: c.id,
          label: `Cycle ${c.number}`,
          sub: `${fmtDate(c.startsOn)} to ${fmtDate(c.endsOn)}${c.status === "current" ? ", current" : ""}`,
          icon: <I.cycle size={14} />,
          selected: c.id === cur,
        })),
      ];
      onPick = (key) => write({ cycleId: key === "none" ? null : key }, key === "none" ? "Removed from cycle" : "Cycle set");
      break;
    }
    case "milestone": {
      const cur = all((i) => i.milestoneId);
      const ms = ix.ws.milestones.filter((m) => m.projectId === first.projectId);
      options = [
        { key: "none", label: "No milestone", selected: cur === null },
        ...ms.map((m) => ({
          key: m.id,
          label: m.name,
          sub: fmtDate(m.targetOn),
          icon: (
            <span className="milestone" style={{ display: "inline-block", border: 0, padding: 0 }}>
              <span className="d" style={{ display: "block" }} />
            </span>
          ),
          selected: m.id === cur,
        })),
      ];
      onPick = (key) => write({ milestoneId: key === "none" ? null : key }, "Milestone set");
      break;
    }
    case "relation":
    case "parent": {
      const rel = req.relation ?? "related";
      options = ix.ws.issues
        .filter((i) => !req.ids.includes(i.id) && (req.kind === "relation" || OPEN.includes(categoryOf(ix, i))))
        .map((i) => ({ key: i.id, label: i.title, sub: i.key, icon: <StatusIcon state={stateOf(ix, i)} /> }));
      onPick = (key) => {
        if (req.kind === "parent") {
          write({ parentId: key }, `Parent: ${ix.issue.get(key)?.key}`);
          return;
        }
        const [fromId, toId] = rel === "blocked by" ? [key, first.id] : [first.id, key];
        const type = rel === "blocked by" || rel === "blocks" ? "blocks" : rel;
        void store.mutate({ op: "relation.create", fromId, toId, type }).catch((e: Error) => toast(e.message));
        toast(`${rel[0]!.toUpperCase()}${rel.slice(1)} ${ix.issue.get(key)?.key}`);
      };
      break;
    }
  }
  const [title, placeholder] = TITLES[req.kind];
  const label = issues.length > 1 ? `${title}: ${issues.length} issues` : `${title}: ${first.key}`;
  return (
    <Picker options={options} placeholder={placeholder} multi={multi} numbers={numbers} onPick={onPick} onClose={close} anchor={req.anchor} title={label} />
  );
}

export function openPicker(kind: PickerRequest["kind"], ids: Id[], el?: Element | null, relation?: PickerRequest["relation"]): void {
  if (!ids.length) return;
  const r = el?.getBoundingClientRect();
  setUi({ picker: { kind, ids, ...(r ? { anchor: { x: r.left, y: r.top, w: r.width, h: r.height } } : {}), ...(relation ? { relation } : {}) } });
}
