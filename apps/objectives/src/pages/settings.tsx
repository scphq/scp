import { useState } from "react";
import { CATEGORY_ORDER } from "../data/query";
import { useIndex, useStore } from "../data/store";
import type { Category } from "../data/types";
import { toast } from "../ui/app-state";
import { I, StatusIcon } from "../ui/icons";
import { AgentAvatar, Avatar, presenceLabel } from "../ui/kit";
import { href, onLink } from "../ui/router";
import { Bar } from "../ui/shell";
import { Empty } from "./issues";

const CATEGORY_NAMES: Record<Category, string> = {
  triage: "Triage",
  backlog: "Backlog",
  unstarted: "Unstarted",
  started: "Started",
  completed: "Completed",
  canceled: "Canceled",
};

export function Settings({ tab, slug }: { tab: "states" | "labels" | "members"; slug: string | null }) {
  const ix = useIndex();
  const space = ix.ws.spaces.find((s) => s.slug === slug) ?? ix.ws.spaces[0];
  if (!space) return <Empty title="No spaces" />;
  const link = (t: string, label: string, s = space.slug) => {
    const path = `/settings/${t}/${s}`;
    return (
      <a key={path} className="nav-item" href={href(path)} onClick={(e) => onLink(e, path)} aria-current={tab === t && s === space.slug ? "page" : undefined}>
        {label}
      </a>
    );
  };
  return (
    <>
      <Bar crumbs={[{ label: "Settings" }, { label: space.name }]} icon={<I.settings size={15} />} />
      <div className="settings">
        <nav className="settings-nav" aria-label="Settings">
          {ix.ws.spaces.map((s) => (
            <div key={s.id} style={{ marginBottom: 12 }}>
              <div className="side-label">{s.name}</div>
              {link("states", "Workflow", s.slug)}
              {link("labels", "Labels", s.slug)}
              {link("members", "Members", s.slug)}
            </div>
          ))}
        </nav>
        <div className="settings-body">
          <div className="page">{tab === "states" ? <States spaceId={space.id} /> : tab === "labels" ? <Labels spaceId={space.id} /> : <Members />}</div>
        </div>
      </div>
    </>
  );
}

function States({ spaceId }: { spaceId: string }) {
  const ix = useIndex();
  const store = useStore();
  const [adding, setAdding] = useState<Category | null>(null);
  const [name, setName] = useState("");
  const states = ix.ws.states.filter((s) => s.spaceId === spaceId);
  const count = (id: string) => ix.ws.issues.filter((i) => i.spaceId === spaceId && i.stateId === id).length;
  return (
    <>
      <h1 className="page-title" style={{ fontSize: 20 }}>
        Workflow
      </h1>
      <p className="page-lead" style={{ fontSize: 13 }}>
        States issues move through. States that wait on a human feed the decision queue.
      </p>
      {CATEGORY_ORDER.map((c) => (
        <div className="sgroup" key={c}>
          <h3 style={{ display: "flex", alignItems: "center" }}>
            {CATEGORY_NAMES[c]}
            <button
              type="button"
              className="icon-btn"
              style={{ marginLeft: "auto", width: 22, height: 22 }}
              aria-label={`Add a ${CATEGORY_NAMES[c]} state`}
              onClick={() => setAdding(c)}
            >
              <I.plus size={12} />
            </button>
          </h3>
          {states
            .filter((s) => s.category === c)
            .sort((a, b) => a.position - b.position)
            .map((s) => (
              <div className="srow" key={s.id}>
                <span className="grip">
                  <I.grip size={14} />
                </span>
                <StatusIcon state={s} />
                <input
                  defaultValue={s.name}
                  aria-label={`${s.name} name`}
                  onKeyDown={(e) => e.stopPropagation()}
                  onBlur={(e) => {
                    if (e.target.value.trim() && e.target.value !== s.name) {
                      void store.mutate({ op: "state.save", spaceId, state: { id: s.id, name: e.target.value.trim() } });
                      toast("State renamed");
                    }
                  }}
                />
                <label className="dim" style={{ display: "inline-flex", gap: 6, alignItems: "center", cursor: "pointer" }}>
                  <input
                    type="checkbox"
                    checked={s.needsHuman}
                    style={{ flex: "none", height: "auto" }}
                    onChange={(e) => void store.mutate({ op: "state.save", spaceId, state: { id: s.id, needsHuman: e.target.checked } })}
                  />
                  waits on a human
                </label>
                <span className="dim" style={{ width: 70, textAlign: "right" }}>
                  {count(s.id)} issues
                </span>
              </div>
            ))}
          {adding === c && (
            <div className="srow">
              <StatusIcon state={{ id: "new", name: "New", category: c, needsHuman: false, color: "" }} />
              <input
                ref={(el) => el?.focus()}
                placeholder="State name"
                value={name}
                onChange={(e) => setName(e.target.value)}
                onKeyDown={(e) => {
                  e.stopPropagation();
                  if (e.key === "Enter" && name.trim()) {
                    void store.mutate({ op: "state.save", spaceId, state: { name: name.trim(), category: c, position: states.length } });
                    setName("");
                    setAdding(null);
                    toast("State added");
                  }
                  if (e.key === "Escape") setAdding(null);
                }}
              />
            </div>
          )}
        </div>
      ))}
    </>
  );
}

const COLORS = ["#d1453b", "#c27c0e", "#3f7d20", "#0f8a6c", "#1a73e8", "#4746d4", "#7a56c9", "#c03d86", "#5f6b7a"];

function Labels({ spaceId }: { spaceId: string }) {
  const ix = useIndex();
  const store = useStore();
  const [name, setName] = useState("");
  const labels = ix.ws.labels.filter((l) => l.spaceId === spaceId);
  const count = (id: string) => ix.ws.issues.filter((i) => i.labelIds.includes(id)).length;
  return (
    <>
      <h1 className="page-title" style={{ fontSize: 20 }}>
        Labels
      </h1>
      <div className="sgroup">
        <div className="srow">
          <I.plus size={14} />
          <input
            placeholder="New label, then Enter"
            value={name}
            onChange={(e) => setName(e.target.value)}
            onKeyDown={(e) => {
              e.stopPropagation();
              if (e.key === "Enter" && name.trim()) {
                void store
                  .mutate({ op: "label.save", spaceId, label: { name: name.trim(), color: COLORS[labels.length % COLORS.length]! } })
                  .catch((err: Error) => toast(err.message));
                setName("");
              }
            }}
          />
        </div>
        {labels.map((l) => (
          <div className="srow" key={l.id}>
            <button
              type="button"
              className="swatch"
              style={{ "--c": l.color, width: 14, height: 14 } as React.CSSProperties}
              aria-label={`Change ${l.name} colour`}
              onClick={() =>
                void store.mutate({ op: "label.save", spaceId, label: { id: l.id, color: COLORS[(COLORS.indexOf(l.color) + 1) % COLORS.length]! } })
              }
            />
            <input
              defaultValue={l.name}
              aria-label={`${l.name} name`}
              onKeyDown={(e) => e.stopPropagation()}
              onBlur={(e) => {
                if (e.target.value.trim() && e.target.value !== l.name)
                  void store.mutate({ op: "label.save", spaceId, label: { id: l.id, name: e.target.value.trim() } });
              }}
            />
            <span className="dim">{count(l.id)} issues</span>
          </div>
        ))}
      </div>
    </>
  );
}

function Members() {
  const ix = useIndex();
  const humans = ix.ws.actors.filter((a) => a.kind === "human");
  const agents = ix.ws.actors.filter((a) => a.kind === "agent");
  const owned = (id: string) => ix.ws.issues.filter((i) => i.ownerId === id).length;
  const working = (id: string) => ix.ws.issues.filter((i) => i.agentId === id).length;
  return (
    <>
      <h1 className="page-title" style={{ fontSize: 20 }}>
        Members
      </h1>
      <p className="page-lead" style={{ fontSize: 13 }}>
        People own items; agents work on them. Agents join with their endpoint id, so a claim survives renames and restarts.
      </p>
      <div className="sgroup">
        <h3>People</h3>
        {humans.map((a) => (
          <div className="srow" key={a.id}>
            <Avatar actor={a} />
            <span style={{ flex: 1 }}>
              {a.name}
              {a.id === ix.ws.me && <span className="dim"> you</span>}
            </span>
            <span className="dim">{a.id === ix.ws.me ? ix.ws.role : "member"}</span>
            <span className="dim" style={{ width: 80, textAlign: "right" }}>
              {owned(a.id)} owned
            </span>
          </div>
        ))}
      </div>
      <div className="sgroup">
        <h3>Agents</h3>
        {agents.map((a) => (
          <div className="srow" key={a.id}>
            <AgentAvatar actor={a} />
            <span style={{ flex: 1, minWidth: 0 }}>
              <span className="mono">{a.name}</span> <span className="dim">{a.address}</span>
            </span>
            <span className="dim" style={{ maxWidth: 260, overflow: "hidden", textOverflow: "ellipsis", whiteSpace: "nowrap" }}>
              {presenceLabel(a)}
            </span>
            <span className="dim" style={{ width: 80, textAlign: "right" }}>
              {working(a.id)} items
            </span>
          </div>
        ))}
      </div>
    </>
  );
}
