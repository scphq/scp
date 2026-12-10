import type { ReactNode } from "react";
import { useIndex } from "../data/store";
import { applyTheme, setUi, useUi } from "./app-state";
import { I, Mark } from "./icons";
import { Avatar, Kbd, MOD, trapTab } from "./kit";
import { SHORTCUTS } from "./keys";
import { href, onLink, type Route, useLocation } from "./router";

function NavItem({
  path,
  icon,
  label,
  count,
  hot,
  current,
  sub,
}: {
  path: string;
  icon: ReactNode;
  label: string;
  count?: number;
  hot?: boolean;
  current: boolean;
  sub?: boolean;
}) {
  return (
    <a className={`nav-item${sub ? " nav-sub" : ""}`} href={href(path)} onClick={(e) => onLink(e, path)} aria-current={current ? "page" : undefined}>
      {icon}
      <span>{label}</span>
      {!!count && <span className={`count${hot ? " hot" : ""}`}>{count}</span>}
    </a>
  );
}

function is(route: Route, page: Route["page"], space?: string): boolean {
  if (route.page !== page) return false;
  return space === undefined || ("space" in route && route.space === space);
}

export function Sidebar() {
  const ix = useIndex();
  const { route } = useLocation();
  const theme = useUi((s) => s.theme);
  const me = ix.actor.get(ix.ws.me);
  const unread = ix.ws.unread;
  const mine = ix.decisions.filter((d) => d.issue.ownerId === ix.ws.me).length;
  return (
    <nav className="side" aria-label="Objectives">
      <div className="side-top">
        <a className="org" href={href("/inbox")} onClick={(e) => onLink(e, "/inbox")}>
          <Mark />
          <span>{ix.ws.org.name}</span>
          <span style={{ color: "var(--dim)", fontWeight: 400 }}>objectives</span>
        </a>
        <button type="button" className="icon-btn" aria-label="Create issue (C)" title="Create issue  C" onClick={() => setUi({ create: { open: true } })}>
          <I.plus size={15} />
        </button>
      </div>
      <button type="button" className="search-btn" onClick={() => setUi({ palette: { open: true, mode: "root" } })}>
        <I.search size={14} />
        <span style={{ whiteSpace: "nowrap" }}>Search or command</span>
        <Kbd keys={[MOD, "K"]} />
      </button>
      <div className="side-scroll">
        <NavItem path="/inbox" icon={<I.inbox />} label="Inbox" count={unread} hot current={is(route, "inbox")} />
        <NavItem path="/my" icon={<I.my />} label="My issues" current={is(route, "my")} />
        <NavItem
          path="/decisions"
          icon={<I.decision />}
          label="Decisions"
          count={mine || ix.decisions.length}
          hot={mine > 0}
          current={is(route, "decisions")}
        />
        <div className="side-group">
          <div className="side-label">Workspace</div>
          <NavItem path="/initiatives" icon={<I.initiative />} label="Initiatives" current={is(route, "initiatives") || is(route, "initiative")} />
          <NavItem
            path="/projects"
            icon={<I.project />}
            label="Projects"
            current={(is(route, "projects") && route.page === "projects" && !route.space) || is(route, "project")}
          />
          <NavItem path="/roadmap" icon={<I.roadmap />} label="Roadmap" current={is(route, "roadmap")} />
          {ix.caps.has("objectives.views") && <NavItem path="/views" icon={<I.views />} label="Views" current={is(route, "views") || is(route, "view")} />}
        </div>
        <div className="side-group">
          <div className="side-label">Spaces</div>
          {ix.ws.spaces.map((s) => (
            <div key={s.id}>
              <NavItem path={`/s/${s.slug}`} icon={<span className="space-key">{s.key.slice(0, 2)}</span>} label={s.name} current={false} />
              <NavItem path={`/s/${s.slug}`} icon={<I.issues size={14} />} label="Issues" sub current={is(route, "issues", s.slug)} />
              <NavItem path={`/s/${s.slug}/projects`} icon={<I.project size={14} />} label="Projects" sub current={is(route, "projects", s.slug)} />
              {ix.caps.has("objectives.cycles") && ix.ws.cycles.some((c) => c.spaceId === s.id) && (
                <NavItem path={`/s/${s.slug}/cycles`} icon={<I.cycle size={14} />} label="Cycles" sub current={is(route, "cycles", s.slug)} />
              )}
            </div>
          ))}
        </div>
      </div>
      <div className="side-foot">
        <span className="me">
          <Avatar actor={me} />
          <span>{me?.name}</span>
        </span>
        <span
          className={`due${ix.live ? "" : ""}`}
          title={ix.live ? "Live updates on" : "Live updates off"}
          style={{ display: "inline-flex", alignItems: "center", gap: 5 }}
        >
          <i className={`pres ${ix.live ? "online working" : "offline"}`} style={{ position: "static", border: 0 }} aria-hidden="true" />
          {ix.live ? "live" : "offline"}
        </span>
        <button
          type="button"
          className="icon-btn"
          aria-label={theme === "dark" ? "Use light theme" : "Use dark theme"}
          onClick={() =>
            applyTheme(theme === "dark" ? "light" : theme === "light" ? "dark" : matchMedia("(prefers-color-scheme: dark)").matches ? "light" : "dark")
          }
        >
          {theme === "dark" ? <I.sun size={14} /> : <I.moon size={14} />}
        </button>
        <a className="icon-btn" href={href("/settings")} onClick={(e) => onLink(e, "/settings")} aria-label="Settings">
          <I.settings size={14} />
        </a>
      </div>
    </nav>
  );
}

export interface Crumb {
  label: string;
  path?: string;
}

export function Bar({ crumbs, children, icon }: { crumbs: Crumb[]; children?: ReactNode; icon?: ReactNode }) {
  return (
    <header className="bar">
      <div className="crumbs">
        {icon}
        {crumbs.map((c, k) => (
          <span key={k} style={{ display: "contents" }}>
            {k > 0 && <span className="sep">/</span>}
            {c.path ? (
              <a href={href(c.path)} onClick={(e) => onLink(e, c.path!)}>
                {c.label}
              </a>
            ) : (
              <strong>{c.label}</strong>
            )}
          </span>
        ))}
      </div>
      <div className="bar-end">{children}</div>
    </header>
  );
}

export function Toast() {
  const t = useUi((s) => s.toast);
  if (!t) return null;
  return (
    <div className="toast" role="status" key={t.key}>
      <I.check size={14} />
      {t.text}
    </div>
  );
}

export function Help() {
  const open = useUi((s) => s.help);
  if (!open) return null;
  const close = () => setUi({ help: false });
  return (
    <>
      <div className="scrim" onMouseDown={close} />
      <div
        className="dialog"
        role="dialog"
        aria-modal="true"
        aria-label="Keyboard shortcuts"
        tabIndex={-1}
        ref={(el) => el?.focus()}
        onKeyDown={(e) => {
          trapTab(e);
          if (e.key === "Escape" || e.key === "?") close();
        }}
      >
        <div className="dialog-head">
          <strong style={{ color: "var(--fg)", fontWeight: 560 }}>Keyboard shortcuts</strong>
          <button type="button" className="icon-btn" style={{ marginLeft: "auto" }} onClick={close} aria-label="Close">
            <I.close size={14} />
          </button>
        </div>
        <div className="help-grid">
          {SHORTCUTS.map(([label, keys]) => (
            <div key={label}>
              {label}
              <Kbd keys={keys} />
            </div>
          ))}
        </div>
      </div>
    </>
  );
}
