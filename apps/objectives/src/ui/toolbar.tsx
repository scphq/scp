import { useState } from "react";
import type { Chips } from "../data/filter";
import { CATEGORY_ORDER, PRIORITY_NAMES } from "../data/query";
import { useIndex } from "../data/store";
import type { Grouping, Id, Priority } from "../data/types";
import type { SortKey } from "../data/wire";
import { I, PriorityIcon, StatusIcon } from "./icons";
import { AgentAvatar, Avatar } from "./kit";
import { type Option, Picker } from "./picker";

export const FIELDS: { key: string; label: string; icon: React.ReactNode }[] = [
  { key: "state", label: "Status", icon: <I.issues size={13} /> },
  { key: "priority", label: "Priority", icon: <I.estimate size={13} /> },
  { key: "owner", label: "Owner", icon: <I.user size={13} /> },
  { key: "agent", label: "Agent", icon: <I.agent size={13} /> },
  { key: "labels", label: "Label", icon: <I.tag size={13} /> },
  { key: "project", label: "Project", icon: <I.project size={13} /> },
  { key: "needs_human", label: "Waiting on a human", icon: <I.decision size={13} /> },
];

export interface Display {
  group: Grouping;
  sort: SortKey[];
  layout: "list" | "board";
}

const GROUPS: [Grouping, string][] = [
  ["state", "Status"],
  ["priority", "Priority"],
  ["owner", "Owner"],
  ["agent", "Agent"],
  ["project", "Project"],
  ["cycle", "Cycle"],
  ["label", "Label"],
  ["none", "No grouping"],
];
const SORTS: [string, string, "asc" | "desc"][] = [
  ["priority", "Priority", "asc"],
  ["updated_at", "Last updated", "desc"],
  ["created_at", "Created", "desc"],
  ["due", "Due date", "asc"],
  ["rank", "Manual", "asc"],
];

type Open = { what: "field" } | { what: "value"; field: string } | { what: "group" } | { what: "sort" };

export function FilterBar({
  chips,
  onChange,
  spaceId,
  display,
  onDisplay,
  extra,
}: {
  chips: Chips;
  onChange(c: Chips): void;
  spaceId?: Id;
  display: Display;
  onDisplay(d: Display): void;
  extra?: React.ReactNode;
}) {
  const ix = useIndex();
  const [open, setOpen] = useState<{ o: Open; r: DOMRect } | null>(null);
  const at = (o: Open) => (e: React.MouseEvent<HTMLElement>) => setOpen({ o, r: e.currentTarget.getBoundingClientRect() });
  const values = (field: string): Option[] => {
    const cur = chips[field] ?? [];
    switch (field) {
      case "state": {
        const states = ix.ws.states
          .filter((s) => s.spaceId === (spaceId ?? ix.ws.spaces[0]?.id))
          .sort((a, b) => CATEGORY_ORDER.indexOf(a.category) - CATEGORY_ORDER.indexOf(b.category) || a.position - b.position);
        return states.map((s) => ({ key: s.id, label: s.name, icon: <StatusIcon state={s} />, selected: cur.includes(s.id) }));
      }
      case "priority":
        return ([1, 2, 3, 4, 0] as Priority[]).map((p) => ({
          key: String(p),
          label: PRIORITY_NAMES[p],
          icon: <PriorityIcon p={p} />,
          selected: cur.includes(p),
        }));
      case "owner":
        return [
          { key: "null", label: "No owner", icon: <Avatar actor={undefined} />, selected: cur.includes(null) },
          ...ix.ws.actors
            .filter((a) => a.kind === "human")
            .map((a) => ({ key: a.id, label: a.name, icon: <Avatar actor={a} />, selected: cur.includes(a.id) })),
        ];
      case "agent":
        return [
          { key: "null", label: "No agent", icon: <AgentAvatar actor={undefined} />, selected: cur.includes(null) },
          ...ix.ws.actors
            .filter((a) => a.kind === "agent")
            .map((a) => ({ key: a.id, label: a.name, icon: <AgentAvatar actor={a} />, selected: cur.includes(a.id) })),
        ];
      case "labels": {
        const seen = new Set<string>();
        return ix.ws.labels
          .filter((l) => !spaceId || l.spaceId === spaceId)
          .filter((l) => {
            if (seen.has(l.name)) return false;
            seen.add(l.name);
            return true;
          })
          .map((l) => ({
            key: l.id,
            label: l.name,
            icon: <span className="swatch" style={{ "--c": l.color } as React.CSSProperties} />,
            selected: cur.includes(l.id),
          }));
      }
      case "project":
        return ix.ws.projects
          .filter((p) => !spaceId || p.spaceId === spaceId)
          .map((p) => ({ key: p.id, label: p.name, icon: <I.project size={14} />, selected: cur.includes(p.id) }));
      case "needs_human":
        return [{ key: "true", label: "Waiting on a human", selected: cur.includes(true) }];
      default:
        return [];
    }
  };
  const toggle = (field: string, key: string) => {
    const v: unknown = key === "null" ? null : key === "true" ? true : field === "priority" ? Number(key) : key;
    const cur = chips[field] ?? [];
    const next = cur.includes(v) ? cur.filter((x) => x !== v) : [...cur, v];
    const c = { ...chips, [field]: next };
    if (!next.length) delete c[field];
    onChange(c);
  };
  const summary = (field: string, vs: unknown[]): string => {
    const one = vs[0];
    const name = (v: unknown): string => {
      if (v === null) return "none";
      if (v === true) return "yes";
      if (field === "priority") return PRIORITY_NAMES[v as Priority];
      if (field === "state") return ix.ws.states.find((s) => s.id === v)?.name ?? String(v);
      if (field === "labels") return ix.ws.labels.find((s) => s.id === v)?.name ?? String(v);
      if (field === "project") return ix.project.get(String(v))?.name ?? String(v);
      return ix.actor.get(String(v))?.name ?? String(v);
    };
    return vs.length === 1 ? name(one) : `${vs.length} values`;
  };
  return (
    <div className="toolbar" role="toolbar" aria-label="Filters and display">
      {Object.entries(chips).map(([field, vs]) => {
        const f = FIELDS.find((x) => x.key === field);
        return (
          <span key={field} className="chip on" style={{ paddingRight: 2 }}>
            <button type="button" onClick={at({ what: "value", field })} style={{ display: "inline-flex", alignItems: "center", gap: 6 }}>
              {f?.icon}
              <span style={{ color: "var(--dim)" }}>{f?.label ?? field}</span>
              {vs.length > 1 ? "is any of" : "is"}
              <b style={{ fontWeight: 520 }}>{summary(field, vs)}</b>
            </button>
            <button
              type="button"
              className="icon-btn"
              style={{ width: 20, height: 20 }}
              aria-label={`Remove ${f?.label ?? field} filter`}
              onClick={() => {
                const c = { ...chips };
                delete c[field];
                onChange(c);
              }}
            >
              <I.close size={11} />
            </button>
          </span>
        );
      })}
      <button type="button" className="chip dashed" onClick={at({ what: "field" })}>
        <I.filter size={13} />
        Filter
      </button>
      <span style={{ marginLeft: "auto", display: "inline-flex", gap: 8, alignItems: "center" }}>
        {extra}
        <button type="button" className="chip" onClick={at({ what: "group" })} aria-label="Group by">
          <I.display size={13} />
          <span style={{ color: "var(--dim)" }}>Group</span> {GROUPS.find(([g]) => g === display.group)?.[1]}
        </button>
        <button type="button" className="chip" onClick={at({ what: "sort" })} aria-label="Order by">
          <I.views size={13} />
          <span style={{ color: "var(--dim)" }}>Order</span> {SORTS.find(([s]) => s === display.sort[0]?.field)?.[1] ?? "Default"}
        </button>
        <span className="seg" role="group" aria-label="Layout">
          <button type="button" aria-pressed={display.layout === "list"} onClick={() => onDisplay({ ...display, layout: "list" })} aria-label="List">
            <I.list size={13} />
          </button>
          <button type="button" aria-pressed={display.layout === "board"} onClick={() => onDisplay({ ...display, layout: "board" })} aria-label="Board">
            <I.board size={13} />
          </button>
        </span>
      </span>
      {open && (
        <Picker
          anchor={{ x: open.r.left, y: open.r.top, w: open.r.width, h: open.r.height }}
          placeholder={
            open.o.what === "field" ? "Filter by..." : open.o.what === "group" ? "Group by..." : open.o.what === "sort" ? "Order by..." : "Values..."
          }
          multi={open.o.what === "value"}
          options={
            open.o.what === "field"
              ? FIELDS.map((f) => ({ key: f.key, label: f.label, icon: f.icon }))
              : open.o.what === "group"
                ? GROUPS.map(([g, l]) => ({ key: g, label: l, selected: g === display.group }))
                : open.o.what === "sort"
                  ? SORTS.map(([s, l]) => ({ key: s, label: l, selected: s === display.sort[0]?.field }))
                  : values(open.o.field)
          }
          onPick={(key) => {
            const o = open.o;
            if (o.what === "field") {
              if (key === "needs_human") onChange({ ...chips, needs_human: [true] });
              else setTimeout(() => setOpen({ o: { what: "value", field: key }, r: open.r }), 0);
            } else if (o.what === "value") toggle(o.field, key);
            else if (o.what === "group") onDisplay({ ...display, group: key as Grouping });
            else {
              const s = SORTS.find(([x]) => x === key)!;
              onDisplay({ ...display, sort: [{ field: s[0], dir: s[2] }] });
            }
          }}
          onClose={() => setOpen(null)}
        />
      )}
    </div>
  );
}
