import { type ReactNode, useEffect, useMemo, useRef, useState } from "react";
import { fuzzy, stateOf } from "../data/query";
import { useIndex, useStore } from "../data/store";
import type { Id } from "../data/types";
import { applyTheme, setUi, targets, toast, ui, useUi } from "./app-state";
import { I, PriorityIcon, StatusIcon } from "./icons";
import { Kbd, MOD, trapTab } from "./kit";
import { openPicker } from "./picker";
import { navigate } from "./router";

interface Command {
  id: string;
  label: string;
  group: string;
  icon: ReactNode;
  keys?: string[];
  sub?: string;
  run(): void;
}

/** the command palette: every action and every destination, plus issue search, behind one input */
export function Palette() {
  const open = useUi((s) => s.palette.open);
  if (!open) return null;
  return <PaletteBody />;
}

function PaletteBody() {
  const ix = useIndex();
  const store = useStore();
  const [q, setQ] = useState("");
  const [active, setActive] = useState(0);
  const input = useRef<HTMLInputElement>(null);
  const list = useRef<HTMLDivElement>(null);
  const ids = useMemo(() => targets(), []);
  const close = () => setUi({ palette: { open: false, mode: "root" } });
  useEffect(() => {
    const prev = document.activeElement as HTMLElement | null;
    input.current?.focus();
    return () => prev?.focus?.();
  }, []);

  const commands = useMemo(() => {
    const c: Command[] = [];
    const target = ids.length === 1 ? ix.issue.get(ids[0]!) : undefined;
    const on = ids.length > 1 ? `${ids.length} issues` : target?.key;
    if (ids.length) {
      const pick = (kind: Parameters<typeof openPicker>[0], label: string, keys: string[], icon: ReactNode) =>
        c.push({ id: `pick-${kind}`, label, group: `Actions on ${on}`, icon, keys, run: () => openPicker(kind, ids) });
      pick("state", "Change status", ["S"], <StatusIcon state={target ? stateOf(ix, target) : undefined} />);
      pick("priority", "Set priority", ["P"], <PriorityIcon p={target?.priority ?? 2} />);
      pick("owner", "Set owner", ["O"], <I.user size={14} />);
      pick("agent", "Set agent", ["A"], <I.agent size={14} />);
      pick("labels", "Labels", ["L"], <I.tag size={14} />);
      pick("due", "Due date", ["D"], <I.calendar size={14} />);
      pick("estimate", "Estimate", ["E"], <I.estimate size={14} />);
      pick("project", "Move to project", ["⇧", "P"], <I.project size={14} />);
      if (ix.caps.has("objectives.cycles") && ix.ws.cycles.length) pick("cycle", "Move to cycle", ["⇧", "C"], <I.cycle size={14} />);
      if (target) {
        c.push({
          id: "rel-blocks",
          label: "Mark as blocking...",
          group: `Actions on ${on}`,
          icon: <I.blocked size={14} />,
          run: () => openPicker("relation", ids, null, "blocks"),
        });
        c.push({
          id: "rel-blocked",
          label: "Mark as blocked by...",
          group: `Actions on ${on}`,
          icon: <I.blocked size={14} />,
          run: () => openPicker("relation", ids, null, "blocked by"),
        });
        c.push({
          id: "rel-related",
          label: "Add related issue...",
          group: `Actions on ${on}`,
          icon: <I.relation size={14} />,
          run: () => openPicker("relation", ids, null, "related"),
        });
        c.push({ id: "parent", label: "Set parent issue...", group: `Actions on ${on}`, icon: <I.sub size={14} />, run: () => openPicker("parent", ids) });
        c.push({
          id: "sub",
          label: "Create sub-issue",
          group: `Actions on ${on}`,
          icon: <I.plus size={14} />,
          run: () =>
            setUi({ create: { open: true, spaceId: target.spaceId, parentId: target.id, ...(target.projectId ? { projectId: target.projectId } : {}) } }),
        });
        c.push({
          id: "claim",
          label: "Assign to me",
          group: `Actions on ${on}`,
          icon: <I.user size={14} />,
          keys: ["I"],
          run: () => void store.mutate({ op: "issue.update", ids, patch: { ownerId: ix.ws.me } }),
        });
        c.push({
          id: "copy",
          label: "Copy issue address",
          group: `Actions on ${on}`,
          icon: <I.copy size={14} />,
          keys: [MOD, "⇧", "."],
          run: () => {
            void navigator.clipboard?.writeText(target.address);
            toast(`Copied ${target.address}`);
          },
        });
      }
    }
    c.push({ id: "create", label: "Create issue", group: "Issues", icon: <I.plus size={14} />, keys: ["C"], run: () => setUi({ create: { open: true } }) });
    const go = (path: string, label: string, icon: ReactNode, keys?: string[]) =>
      c.push({ id: `go-${path}`, label, group: "Go to", icon, ...(keys ? { keys } : {}), run: () => navigate(path) });
    go("/inbox", "Inbox", <I.inbox size={14} />, ["G", "I"]);
    go("/my", "My issues", <I.my size={14} />, ["G", "M"]);
    go("/decisions", "Decision queue", <I.decision size={14} />, ["G", "D"]);
    go("/initiatives", "Initiatives", <I.initiative size={14} />, ["G", "N"]);
    go("/projects", "Projects", <I.project size={14} />, ["G", "P"]);
    go("/roadmap", "Roadmap", <I.roadmap size={14} />, ["G", "R"]);
    go("/views", "Views", <I.views size={14} />, ["G", "V"]);
    go("/settings", "Settings", <I.settings size={14} />, ["G", "S"]);
    for (const s of ix.ws.spaces) {
      go(`/s/${s.slug}`, `${s.name} issues`, <span className="space-key">{s.key.slice(0, 2)}</span>);
      go(`/s/${s.slug}/board`, `${s.name} board`, <I.board size={14} />);
      if (ix.caps.has("objectives.cycles") && ix.ws.cycles.some((c) => c.spaceId === s.id))
        go(`/s/${s.slug}/cycles`, `${s.name} cycles`, <I.cycle size={14} />);
    }
    for (const v of ix.ws.views) go(`/views/${v.id}`, v.name, <I.views size={14} />);
    const theme = ui().theme;
    c.push({
      id: "theme",
      label: theme === "dark" ? "Switch to light theme" : "Switch to dark theme",
      group: "Preferences",
      icon: theme === "dark" ? <I.sun size={14} /> : <I.moon size={14} />,
      run: () => applyTheme(theme === "dark" ? "light" : "dark"),
    });
    c.push({ id: "theme-system", label: "Use the system theme", group: "Preferences", icon: <I.display size={14} />, run: () => applyTheme("system") });
    c.push({ id: "help", label: "Keyboard shortcuts", group: "Preferences", icon: <I.more size={14} />, keys: ["?"], run: () => setUi({ help: true }) });
    return c;
  }, [ix, ids, store]);

  const shown = useMemo(() => {
    const term = q.trim();
    if (!term) return commands;
    const scored: [number, Command][] = commands.map((c) => [fuzzy(c.label, term), c] as [number, Command]).filter(([s]) => s > 0);
    const issues: [number, Command][] = [];
    for (const i of ix.ws.issues) {
      const s = i.key.toLowerCase() === term.toLowerCase() ? 9 : fuzzy(i.title, term);
      if (s >= 2)
        issues.push([
          s,
          {
            id: `issue-${i.id}`,
            label: i.title,
            sub: i.key,
            group: "Issues",
            icon: <StatusIcon state={stateOf(ix, i)} />,
            run: () => navigate(`?peek=${i.key}`),
          },
        ]);
      if (issues.length > 200) break;
    }
    for (const p of ix.ws.projects) {
      const s = fuzzy(p.name, term);
      if (s >= 2)
        issues.push([
          s - 0.5,
          { id: `p-${p.id}`, label: p.name, sub: p.key, group: "Projects", icon: <I.project size={14} />, run: () => navigate(`/project/${p.key}`) },
        ]);
    }
    const top = issues.sort((a, b) => b[0] - a[0]).slice(0, 8);
    return [...scored.sort((a, b) => b[0] - a[0]), ...top].map(([, c]) => c);
  }, [q, commands, ix]);

  useEffect(() => setActive(0), [q]);
  useEffect(() => {
    list.current?.querySelector(`[data-index="${active}"]`)?.scrollIntoView({ block: "nearest" });
  }, [active]);

  const run = (c: Command | undefined) => {
    if (!c) return;
    close();
    c.run();
  };
  const onKey = (e: React.KeyboardEvent<HTMLElement>) => {
    e.stopPropagation();
    trapTab(e);
    if (e.key === "ArrowDown" || (e.ctrlKey && e.key === "n")) {
      e.preventDefault();
      setActive((a) => Math.min(shown.length - 1, a + 1));
    } else if (e.key === "ArrowUp" || (e.ctrlKey && e.key === "p")) {
      e.preventDefault();
      setActive((a) => Math.max(0, a - 1));
    } else if (e.key === "Enter") {
      e.preventDefault();
      run(shown[active]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      close();
    }
  };
  const target = ids.length === 1 ? ix.issue.get(ids[0]!) : undefined;
  return (
    <>
      <div className="scrim" onMouseDown={close} />
      <div className="palette" role="dialog" aria-label="Command palette" onKeyDown={onKey}>
        {ids.length > 0 && (
          <div className="palette-ctx">
            <span className="chip">
              {target ? (
                <>
                  <StatusIcon state={stateOf(ix, target)} size={12} />
                  <span className="mono">{target.key}</span> {target.title.length > 48 ? `${target.title.slice(0, 48)}...` : target.title}
                </>
              ) : (
                `${ids.length} issues selected`
              )}
            </span>
          </div>
        )}
        <input
          ref={input}
          value={q}
          onChange={(e) => setQ(e.target.value)}
          placeholder="Type a command or search issues..."
          role="combobox"
          aria-expanded="true"
          aria-controls="palette-list"
          aria-activedescendant={shown[active] ? `cmd-${shown[active]!.id}` : undefined}
        />
        <div className="pop-list" id="palette-list" role="listbox" ref={list}>
          {shown.length === 0 && (
            <div className="empty" style={{ padding: 32 }}>
              Nothing matches "{q}"
            </div>
          )}
          {shown.map((c, k) => (
            <div key={c.id}>
              {(k === 0 || shown[k - 1]!.group !== c.group) && <div className="opt-head">{c.group}</div>}
              <button
                type="button"
                id={`cmd-${c.id}`}
                className="opt"
                role="option"
                aria-selected={k === active}
                data-active={k === active}
                data-index={k}
                onMouseMove={() => setActive(k)}
                onClick={() => run(c)}
              >
                {c.icon}
                <span className="opt-label">
                  {c.label}
                  {c.sub && <span className="opt-hint"> {c.sub}</span>}
                </span>
                {c.keys && <Kbd keys={c.keys} />}
              </button>
            </div>
          ))}
        </div>
        <div className="palette-foot">
          <span>
            <Kbd keys={["↑", "↓"]} /> move
          </span>
          <span>
            <Kbd keys={["↵"]} /> run
          </span>
          <span>
            <Kbd keys={["esc"]} /> close
          </span>
        </div>
      </div>
    </>
  );
}

export function selectIds(ids: Id[]): void {
  setUi({ selection: ids });
}
