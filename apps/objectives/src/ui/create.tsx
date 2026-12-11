import { useEffect, useRef, useState } from "react";
import { CATEGORY_ORDER, PRIORITY_NAMES } from "../data/query";
import type { IssuePatch } from "../data/source";
import { useIndex, useStore } from "../data/store";
import type { Id, Priority } from "../data/types";
import { setUi, toast, useUi } from "./app-state";
import { I, PriorityIcon, StatusIcon } from "./icons";
import { AgentAvatar, Avatar, Due, Kbd, MOD, trapTab } from "./kit";
import { dueFromText, type Option, Picker } from "./picker";
import { navigate, useLocation } from "./router";

type Field = "space" | "state" | "priority" | "owner" | "agent" | "labels" | "project" | "due" | "estimate";

/** what a guest may set on a new issue (SPEC 21.6); its state is the space's triage state */
const GUEST_FIELDS = new Set<Field>(["priority", "labels", "project", "due", "estimate"]);

export function CreateDialog() {
  const open = useUi((s) => s.create.open);
  const ix = useIndex();
  if (!open) return null;
  return ix.ws.spaces.length ? <CreateBody /> : <NoSpace />;
}

function NoSpace() {
  const close = () => setUi({ create: { open: false } });
  const ok = useRef<HTMLButtonElement>(null);
  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    ok.current?.focus();
    return () => prev?.focus?.();
  }, []);
  return (
    <>
      <div className="scrim" onMouseDown={close} />
      <div
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-label="Create issue"
        onKeyDown={(e) => {
          e.stopPropagation();
          if (e.key === "Escape") close();
        }}
      >
        <div className="dialog-head">
          <span>New issue</span>
          <button type="button" className="icon-btn" style={{ marginLeft: "auto" }} onClick={close} aria-label="Close">
            <I.close size={14} />
          </button>
        </div>
        <div className="dialog-body">
          <p className="hint">There is no space to file an issue in yet. Ask an admin to create one or to add you to one.</p>
        </div>
        <div className="dialog-foot">
          <button type="button" className="btn primary" style={{ marginLeft: "auto" }} onClick={close} ref={ok}>
            Close
          </button>
        </div>
      </div>
    </>
  );
}

function CreateBody() {
  const ix = useIndex();
  const store = useStore();
  const preset = useUi((s) => s.create);
  const { route } = useLocation();
  const routeSpace = "space" in route && route.space ? ix.ws.spaces.find((s) => s.slug === route.space)?.id : undefined;
  const [spaceId, setSpaceId] = useState<Id>(preset.spaceId ?? routeSpace ?? ix.ws.spaces[0]!.id);
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [more, setMore] = useState(false);
  const [set, setSet] = useState<IssuePatch>({
    stateId: preset.stateId ?? "todo",
    priority: 0,
    ownerId: ix.ws.me,
    agentId: null,
    labelIds: [],
    ...(preset.projectId ? { projectId: preset.projectId } : {}),
    ...(preset.parentId ? { parentId: preset.parentId } : {}),
  });
  const [picking, setPicking] = useState<{ field: Field; el: DOMRect } | null>(null);
  const titleRef = useRef<HTMLInputElement>(null);
  const close = () => setUi({ create: { open: false } });
  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    titleRef.current?.focus();
    return () => prev?.focus?.();
  }, []);

  const space = ix.ws.spaces.find((s) => s.id === spaceId) ?? ix.ws.spaces[0]!;
  const guest = space.role === "guest";
  const allowed = (f: Field) => !guest || GUEST_FIELDS.has(f);
  const states = ix.ws.states
    .filter((s) => s.spaceId === spaceId)
    .sort((a, b) => CATEGORY_ORDER.indexOf(a.category) - CATEGORY_ORDER.indexOf(b.category) || a.position - b.position);
  const state = states.find((s) => s.id === set.stateId);
  const owner = set.ownerId ? ix.actor.get(set.ownerId) : undefined;
  const agent = set.agentId ? ix.actor.get(set.agentId) : undefined;
  const project = set.projectId ? ix.project.get(set.projectId) : undefined;
  const parent = set.parentId ? ix.issue.get(set.parentId) : undefined;

  const submit = async () => {
    if (!title.trim()) {
      titleRef.current?.focus();
      return;
    }
    const fields: IssuePatch = guest
      ? {
          ...(set.priority ? { priority: set.priority } : {}),
          ...(set.labelIds?.length ? { labelIds: set.labelIds } : {}),
          ...(set.estimate != null ? { estimate: set.estimate } : {}),
          ...(set.due ? { due: set.due } : {}),
          ...(set.parentId ? { parentId: set.parentId } : set.projectId ? { projectId: set.projectId } : {}),
        }
      : set;
    const d = await store
      .mutate({ op: "issue.create", spaceId: space.id, title: title.trim(), set: { ...fields, ...(body ? { body } : {}) } })
      .catch((e: Error) => {
        toast(e.message);
        return null;
      });
    if (!d?.id) return;
    const created = ix.issue.get(d.id) ?? store.index.issue.get(d.id);
    toast(`Created ${created?.key ?? "issue"}`);
    if (more) {
      setTitle("");
      setBody("");
      titleRef.current?.focus();
    } else {
      close();
      if (created) navigate(`?peek=${created.key}`);
    }
  };

  const options = (f: Field): Option[] => {
    switch (f) {
      case "space":
        return ix.ws.spaces.map((s) => ({
          key: s.id,
          label: s.name,
          sub: s.key,
          icon: <span className="space-key">{s.key.slice(0, 2)}</span>,
          selected: s.id === spaceId,
        }));
      case "state":
        return states.map((s, k) => ({ key: s.id, label: s.name, icon: <StatusIcon state={s} />, hint: String(k + 1), selected: s.id === set.stateId }));
      case "priority":
        return ([0, 1, 2, 3, 4] as Priority[]).map((p) => ({
          key: String(p),
          label: PRIORITY_NAMES[p],
          icon: <PriorityIcon p={p} />,
          hint: String(p),
          selected: p === set.priority,
        }));
      case "owner":
        return [
          { key: "none", label: "No owner", icon: <Avatar actor={undefined} /> },
          ...ix.ws.actors
            .filter((a) => a.kind === "human")
            .map((a) => ({ key: a.id, label: a.name, icon: <Avatar actor={a} />, selected: a.id === set.ownerId })),
        ];
      case "agent":
        return [
          { key: "none", label: "No agent", icon: <AgentAvatar actor={undefined} /> },
          ...ix.ws.actors
            .filter((a) => a.kind === "agent")
            .map((a) => ({ key: a.id, label: a.name, sub: a.presence ?? "", icon: <AgentAvatar actor={a} />, selected: a.id === set.agentId })),
        ];
      case "labels":
        return ix.ws.labels
          .filter((l) => l.spaceId === spaceId)
          .map((l) => ({
            key: l.id,
            label: l.name,
            icon: <span className="swatch" style={{ "--c": l.color } as React.CSSProperties} />,
            selected: set.labelIds?.includes(l.id) ?? false,
          }));
      case "project":
        return [
          { key: "none", label: "No project", icon: <I.project size={14} /> },
          ...ix.ws.projects
            .filter((p) => p.spaceId === spaceId)
            .map((p) => ({ key: p.id, label: p.name, icon: <I.project size={14} />, selected: p.id === set.projectId })),
        ];
      case "due":
        return [
          { key: "+0d", label: "Today" },
          { key: "+1d", label: "Tomorrow" },
          { key: "+7d", label: "In one week" },
          { key: "+14d", label: "In two weeks" },
          { key: "none", label: "No due date" },
          { key: "typed", label: "Custom date", sub: "type it above", always: true },
        ];
      case "estimate":
        return [
          { key: "none", label: "No estimate" },
          ...[1, 2, 3, 5, 8, 13].map((n) => ({ key: String(n), label: `${n} points`, selected: n === set.estimate })),
        ];
    }
  };
  const choose = (f: Field, key: string, q: string) => {
    const none = key === "none";
    if (f === "space") {
      setSpaceId(key);
      setSet((s) => ({ ...s, labelIds: [], projectId: null }));
    } else if (f === "state") setSet((s) => ({ ...s, stateId: key }));
    else if (f === "priority") setSet((s) => ({ ...s, priority: Number(key) as Priority }));
    else if (f === "owner") setSet((s) => ({ ...s, ownerId: none ? null : key }));
    else if (f === "agent") setSet((s) => ({ ...s, agentId: none ? null : key }));
    else if (f === "project") setSet((s) => ({ ...s, projectId: none ? null : key }));
    else if (f === "estimate") setSet((s) => ({ ...s, estimate: none ? null : Number(key) }));
    else if (f === "labels")
      setSet((s) => ({ ...s, labelIds: s.labelIds?.includes(key) ? s.labelIds.filter((x) => x !== key) : [...(s.labelIds ?? []), key] }));
    else if (f === "due") setSet((s) => ({ ...s, due: none ? null : dueFromText(key === "typed" ? q : key) }));
  };
  const chip = (f: Field, content: React.ReactNode, on: boolean, label: string) =>
    allowed(f) && (
      <button
        type="button"
        className={`chip${on ? "" : " dashed"}`}
        aria-label={label}
        onClick={(e) => setPicking({ field: f, el: e.currentTarget.getBoundingClientRect() })}
      >
        {content}
      </button>
    );

  return (
    <>
      <div className="scrim" onMouseDown={close} />
      <div
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-label="Create issue"
        onKeyDown={(e) => {
          e.stopPropagation();
          if (!picking) trapTab(e);
          if (e.key === "Escape" && !picking) close();
          if (e.key === "Enter" && (e.metaKey || e.ctrlKey)) {
            e.preventDefault();
            void submit();
          }
        }}
      >
        <div className="dialog-head">
          <button type="button" className="crumb" onClick={(e) => setPicking({ field: "space", el: e.currentTarget.getBoundingClientRect() })}>
            <span className="space-key">{space.key.slice(0, 2)}</span>
            {space.name}
          </button>
          <I.chevron size={12} />
          <span>{parent ? `Sub-issue of ${parent.key}` : "New issue"}</span>
          <button type="button" className="icon-btn" style={{ marginLeft: "auto" }} onClick={close} aria-label="Close">
            <I.close size={14} />
          </button>
        </div>
        <div className="dialog-body">
          <input
            ref={titleRef}
            className="dialog-title"
            placeholder="Issue title"
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            aria-label="Title"
          />
          <textarea
            className="dialog-desc"
            placeholder="Add a description, or a brief for the agent..."
            value={body}
            onChange={(e) => setBody(e.target.value)}
            aria-label="Description"
          />
        </div>
        <div className="dialog-props">
          {chip(
            "state",
            <>
              <StatusIcon state={state} size={12} />
              {state?.name}
            </>,
            true,
            "Status",
          )}
          {chip(
            "priority",
            <>
              <PriorityIcon p={set.priority ?? 0} size={12} />
              {set.priority ? PRIORITY_NAMES[set.priority] : "Priority"}
            </>,
            !!set.priority,
            "Priority",
          )}
          {chip(
            "owner",
            <>
              <Avatar actor={owner} />
              {owner ? owner.name : "Owner"}
            </>,
            !!owner,
            "Owner",
          )}
          {chip(
            "agent",
            <>
              <AgentAvatar actor={agent} />
              {agent ? agent.name : "Agent"}
            </>,
            !!agent,
            "Agent",
          )}
          {chip(
            "labels",
            <>
              <I.tag size={12} />
              {set.labelIds?.length ? set.labelIds.map((l) => ix.ws.labels.find((x) => x.id === l)?.name).join(", ") : "Labels"}
            </>,
            !!set.labelIds?.length,
            "Labels",
          )}
          {chip(
            "project",
            <>
              <I.project size={12} />
              {project ? project.name : "Project"}
            </>,
            !!project,
            "Project",
          )}
          {chip(
            "due",
            <>
              <I.calendar size={12} />
              {set.due ? <Due day={set.due} /> : "Due date"}
            </>,
            !!set.due,
            "Due date",
          )}
          {chip(
            "estimate",
            <>
              <I.estimate size={12} />
              {set.estimate ? `${set.estimate} points` : "Estimate"}
            </>,
            !!set.estimate,
            "Estimate",
          )}
        </div>
        <div className="dialog-foot">
          <label className="hint" style={{ display: "inline-flex", alignItems: "center", gap: 6, cursor: "pointer" }}>
            <input type="checkbox" checked={more} onChange={(e) => setMore(e.target.checked)} /> Create more
          </label>
          <span className="hint" style={{ marginLeft: "auto" }}>
            <Kbd keys={[MOD, "↵"]} />
          </span>
          <button type="button" className="btn primary" onClick={() => void submit()}>
            Create issue
          </button>
        </div>
      </div>
      {picking && (
        <Picker
          options={options(picking.field)}
          placeholder={picking.field === "due" ? "A date like 2026-12-24 or +3d" : `${picking.field[0]!.toUpperCase()}${picking.field.slice(1)}...`}
          multi={picking.field === "labels"}
          numbers={picking.field === "state" || picking.field === "priority"}
          anchor={{ x: picking.el.left, y: picking.el.top, w: picking.el.width, h: picking.el.height }}
          onPick={(k, q) => choose(picking.field, k, q)}
          onClose={() => setPicking(null)}
        />
      )}
    </>
  );
}
