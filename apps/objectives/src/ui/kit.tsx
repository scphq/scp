import type { Actor, Health, Label } from "../data/types";
import { Harness } from "./icons";

let fixed: (() => number) | null = null;
/** pins the clock to another source, the mock's, so its fixed data reads the same in every screenshot */
export function setClock(ms: number | (() => number) | null): void {
  fixed = typeof ms === "number" ? () => ms : ms;
}
export function now(): number {
  return fixed ? fixed() : Date.now();
}
export function today(): string {
  return new Date(now()).toISOString().slice(0, 10);
}

export function ago(at: string | null | undefined): string {
  if (!at) return "";
  const s = Math.max(0, Math.round((now() - Date.parse(at)) / 1000));
  if (s < 60) return "now";
  if (s < 3600) return `${Math.floor(s / 60)}m`;
  if (s < 86_400) return `${Math.floor(s / 3600)}h`;
  if (s < 86_400 * 30) return `${Math.floor(s / 86_400)}d`;
  return fmtDate(at.slice(0, 10));
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

export function fmtDate(day: string | null | undefined, year = false): string {
  if (!day) return "";
  const [y, m, d] = day.split("-").map(Number);
  return `${MONTHS[(m ?? 1) - 1]} ${d}${year ? ` ${y}` : ""}`;
}

export function daysUntil(day: string): number {
  return Math.round((Date.parse(day) - Date.parse(today())) / 86_400_000);
}

const SWATCH = ["#4746d4", "#0f6f57", "#9a4a1c", "#6a4bb8", "#2f5f9e", "#8a3a6b", "#5a6170", "#7a5d00"];

function hash(s: string): number {
  let h = 0;
  for (let i = 0; i < s.length; i++) h = (h * 31 + s.charCodeAt(i)) | 0;
  return Math.abs(h);
}

export function initials(name: string): string {
  const parts = name.split(/[\s-]+/).filter(Boolean);
  return ((parts[0]?.[0] ?? "?") + (parts[1]?.[0] ?? "")).toUpperCase();
}

export function Avatar({ actor, lg }: { actor: Actor | undefined; lg?: boolean | undefined }) {
  if (!actor)
    return (
      <span className={`av none${lg ? " lg" : ""}`} role="img" aria-label="No owner">
        <svg width="10" height="10" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.6" aria-hidden="true">
          <path d="M5.5 5.5a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0M3 13.5c.6-2.3 2.6-3.5 5-3.5s4.4 1.2 5 3.5" />
        </svg>
      </span>
    );
  if (actor.kind === "agent") return <AgentAvatar actor={actor} lg={lg} />;
  return (
    <span
      className={`av${lg ? " lg" : ""}`}
      style={{ background: SWATCH[hash(actor.id) % SWATCH.length] }}
      role="img"
      aria-label={actor.name}
      title={actor.name}
    >
      {initials(actor.name)}
    </span>
  );
}

export function presenceLabel(a: Actor): string {
  const p = a.presence ?? "offline";
  return a.status ? `${p}, ${a.status.state}: ${a.status.note}` : p;
}

export function AgentAvatar({ actor, lg }: { actor: Actor | undefined; lg?: boolean | undefined }) {
  if (!actor)
    return (
      <span className={`agent-av${lg ? " lg" : ""}`} role="img" aria-label="No agent" style={{ borderStyle: "dashed" }}>
        <svg width={lg ? 14 : 10} height={lg ? 14 : 10} viewBox="0 0 16 16" fill="none" stroke="var(--faint)" strokeWidth="1.5" aria-hidden="true">
          <path d="M3.5 5.5h9v7h-9zM8 5.5V3M6 8.5h.01M10 8.5h.01" />
        </svg>
      </span>
    );
  const working = actor.status?.state === "working" && actor.presence === "online";
  return (
    <span className={`agent-av${lg ? " lg" : ""}`} title={`${actor.name}: ${presenceLabel(actor)}`}>
      <Harness harness={actor.harness ?? actor.name} size={lg ? 15 : 11} />
      <i className={`pres ${actor.presence ?? "offline"}${working ? " working" : ""}`} aria-hidden="true" />
      <span className="sr">{presenceLabel(actor)}</span>
    </span>
  );
}

/** the two roles every item carries: the human owner, then the working agent */
export function Roles({ owner, agent, names = true }: { owner: Actor | undefined; agent: Actor | undefined; names?: boolean }) {
  return (
    <span className="roles">
      <span className="sr">Owner </span>
      <Avatar actor={owner} />
      <span className="role-sep" aria-hidden="true" />
      <span className="sr">Agent </span>
      <AgentAvatar actor={agent} />
      {names && agent && <span className="agent-name">{agent.name}</span>}
    </span>
  );
}

export function LabelChip({ label }: { label: Label }) {
  return (
    <span className="label" style={{ "--c": label.color } as React.CSSProperties}>
      <i aria-hidden="true" />
      {label.name}
    </span>
  );
}

const HEALTH_NAMES: Record<Health, string> = { on_track: "On track", at_risk: "At risk", off_track: "Off track" };

export function HealthBadge({ health, stale }: { health: Health | null | undefined; stale?: boolean }) {
  return (
    <span className={`health ${health ?? "none"}`}>
      <i aria-hidden="true" />
      {health ? HEALTH_NAMES[health] : "No update"}
      {stale && <span className="due"> stale</span>}
    </span>
  );
}

export function Meter({ ratio, started = 0, width }: { ratio: number; started?: number; width?: number }) {
  return (
    <span
      className="meter"
      style={width ? { width } : undefined}
      role="progressbar"
      aria-valuenow={Math.round(ratio * 100)}
      aria-valuemin={0}
      aria-valuemax={100}
    >
      <b style={{ width: `${Math.min(100, (ratio + started) * 100)}%` }} />
      <i style={{ width: `${ratio * 100}%` }} />
    </span>
  );
}

/** a square progress mark: the scp square, filled from the bottom */
export function Ring({ ratio, size = 14 }: { ratio: number; size?: number }) {
  const h = 11 * Math.max(0, Math.min(1, ratio));
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" className="ring" aria-hidden="true">
      <rect x="2" y="2" width="12" height="12" fill="none" stroke="var(--line)" strokeWidth="1.5" />
      <rect x="2.5" y={13.5 - h} width="11" height={h} fill="currentColor" />
    </svg>
  );
}

export function Due({ day, done }: { day: string | null; done?: boolean }) {
  if (!day) return null;
  const n = daysUntil(day);
  const cls = done ? "" : n < 0 ? " late" : n <= 2 ? " soon" : "";
  const text = n === 0 ? "Today" : n === 1 ? "Tomorrow" : n === -1 ? "Yesterday" : fmtDate(day);
  return (
    <span className={`due${cls}`} title={`Due ${fmtDate(day, true)}`}>
      {text}
    </span>
  );
}

export function Kbd({ keys }: { keys: string[] }) {
  return (
    <span className="kbds">
      {keys.map((k) => (
        <kbd key={k}>{k}</kbd>
      ))}
    </span>
  );
}

export const isMac = typeof navigator !== "undefined" && /Mac|iPhone|iPad/.test(navigator.platform || navigator.userAgent);
export const MOD = isMac ? "⌘" : "Ctrl";

/** a tiny markdown subset for bodies and comments: paragraphs, bullets and inline code */
export function Markdown({ text }: { text: string }) {
  const blocks = text.split(/\n{2,}/);
  const inline = (s: string) =>
    s.split(/(`[^`]+`)/g).map((part, k) => (part.startsWith("`") && part.endsWith("`") && part.length > 1 ? <code key={k}>{part.slice(1, -1)}</code> : part));
  return (
    <>
      {blocks.map((b, k) => {
        const lines = b.split("\n");
        if (lines.every((l) => /^\s*[-*] /.test(l)))
          return (
            <ul key={k}>
              {lines.map((l, j) => (
                <li key={j}>{inline(l.replace(/^\s*[-*] /, ""))}</li>
              ))}
            </ul>
          );
        return <p key={k}>{inline(b)}</p>;
      })}
    </>
  );
}

const FOCUSABLE = 'a[href], button:not([disabled]), input:not([disabled]), textarea:not([disabled]), select:not([disabled]), [tabindex]:not([tabindex="-1"])';

/** keeps Tab inside a modal overlay: from the last control it wraps to the first, and back */
export function trapTab(e: React.KeyboardEvent<HTMLElement>): void {
  if (e.key !== "Tab") return;
  const items = [...e.currentTarget.querySelectorAll<HTMLElement>(FOCUSABLE)];
  if (items.length === 0) {
    e.preventDefault();
    return;
  }
  const first = items[0]!;
  const last = items[items.length - 1]!;
  if (e.shiftKey && (document.activeElement === first || !e.currentTarget.contains(document.activeElement))) {
    e.preventDefault();
    last.focus();
  } else if (!e.shiftKey && (document.activeElement === last || !e.currentTarget.contains(document.activeElement))) {
    e.preventDefault();
    first.focus();
  }
}
