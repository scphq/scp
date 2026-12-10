import { harnessIcon, ICON_PATHS } from "../../../relay/src/harness-icons";
import type { Category, Priority, WorkflowState } from "../data/types";

type P = { size?: number; className?: string; title?: string };

/** a 16-grid line icon, square caps and joins: the scp mark is built from squares */
function line(d: string, extra?: (s: number) => React.ReactNode) {
  return function Icon({ size = 16, className, title }: P) {
    return (
      <svg
        width={size}
        height={size}
        viewBox="0 0 16 16"
        fill="none"
        stroke="currentColor"
        strokeWidth={1.4}
        strokeLinecap="square"
        strokeLinejoin="miter"
        className={className}
        aria-hidden={title ? undefined : true}
        role={title ? "img" : undefined}
        aria-label={title}
      >
        <path d={d} />
        {extra?.(size)}
      </svg>
    );
  };
}

export const I = {
  inbox: line("M2.5 9.5h3l1 2h3l1-2h3M2.5 9.5V3.5h11v6M2.5 9.5v3h11v-3"),
  my: line("M5.5 5.5a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0M3 13.5c.6-2.3 2.6-3.5 5-3.5s4.4 1.2 5 3.5"),
  decision: line("M8 2l6 6-6 6-6-6zM8 5.5v3.2M8 10.6v.4"),
  views: line("M2.5 4.5h11M2.5 8h11M2.5 11.5h7"),
  initiative: line("M3.5 13.5V2.5M3.5 3h8l-1.6 2.75L11.5 8.5h-8"),
  roadmap: line("M2.5 3.5h6M5.5 8h8M3.5 12.5h5"),
  project: line("M2.5 4.5l5.5-2.5 5.5 2.5v7l-5.5 2.5-5.5-2.5zM2.5 4.5l5.5 2.5 5.5-2.5M8 7v7"),
  issues: line("M2.5 2.5h11v11h-11zM5.5 8h5"),
  cycle: line("M13 8a5 5 0 0 1-9.3 2.5M3 8a5 5 0 0 1 9.3-2.5M12.5 2.5v3h-3M3.5 13.5v-3h3"),
  settings: line("M2.5 4.5h7M12.5 4.5h1M2.5 11.5h1M6.5 11.5h7M9.5 3v3M5 10v3"),
  search: line("M7 2.5a4.5 4.5 0 1 0 0 9a4.5 4.5 0 1 0 0-9M10.3 10.3l3.2 3.2"),
  plus: line("M8 3v10M3 8h10"),
  close: line("M4 4l8 8M12 4l-8 8"),
  chevron: line("M6 4l4 4-4 4"),
  chevronDown: line("M4 6l4 4 4-4"),
  list: line("M2.5 4h11M2.5 8h11M2.5 12h11"),
  board: line("M2.5 2.5h3v11h-3zM6.5 2.5h3v7h-3zM10.5 2.5h3v9h-3z"),
  timeline: line("M2.5 4.5h5M5.5 8h6M8.5 11.5h5"),
  filter: line("M2.5 3.5h11l-4.2 5v4l-2.6 1.5v-5.5z"),
  display: line("M2.5 5.5h11M2.5 10.5h11M5.5 3.5v4M10.5 8.5v4"),
  link: line("M7 9a2.5 2.5 0 0 0 3.5 0l2-2a2.5 2.5 0 0 0-3.5-3.5l-.7.7M9 7a2.5 2.5 0 0 0-3.5 0l-2 2A2.5 2.5 0 0 0 7 12.5l.7-.7"),
  pr: line("M4.5 5.5v5M4.5 3.5a1 1 0 1 0 0 .01M4.5 12.5a1 1 0 1 0 0 .01M11.5 12.5a1 1 0 1 0 0 .01M11.5 10.5V6a2 2 0 0 0-2-2H7.5M9 2.5L7.5 4 9 5.5"),
  merged: line("M4.5 5.5v7M4.5 3.5a1 1 0 1 0 0 .01M11.5 10.5a1 1 0 1 0 0 .01M4.5 5.5c0 3 2.5 5 5 5"),
  commit: line("M8 5.5a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5M2 8h3.5M10.5 8H14"),
  release: line("M2.5 2.5h5.5l5.5 5.5-5.5 5.5-5.5-5.5zM5.5 5.5h.01"),
  doc: line("M3.5 1.5h6l3 3v10h-9zM9.5 1.5v3h3M5.5 8.5h5M5.5 11h5"),
  attachment: line("M11.5 7l-4.3 4.3a2.5 2.5 0 0 1-3.5-3.5l4.8-4.8a1.7 1.7 0 0 1 2.4 2.4L6.3 10a.8.8 0 0 1-1.2-1.2L9 5"),
  comment: line("M2.5 3.5h11v7.5H7l-3 2.5V11H2.5z"),
  check: line("M3.5 8.5l3 3 6-7"),
  more: line("M3.5 8h.01M8 8h.01M12.5 8h.01"),
  arrow: line("M3 8h9.5M9 4.5L12.5 8 9 11.5"),
  sun: line("M8 5.5a2.5 2.5 0 1 0 0 5a2.5 2.5 0 1 0 0-5M8 1.5v1.5M8 13v1.5M1.5 8H3M13 8h1.5M3.4 3.4l1 1M11.6 11.6l1 1M3.4 12.6l1-1M11.6 4.4l1-1"),
  moon: line("M13 9.5A5.5 5.5 0 0 1 6.5 3a5.5 5.5 0 1 0 6.5 6.5z"),
  calendar: line("M2.5 3.5h11v10h-11zM2.5 6.5h11M5.5 2v3M10.5 2v3"),
  estimate: line("M8 2.5l5.5 10h-11z"),
  tag: line("M2.5 2.5h5.5l5.5 5.5-5.5 5.5-5.5-5.5zM5.5 5.5h.01"),
  user: line("M5.5 5.5a2.5 2.5 0 1 0 5 0a2.5 2.5 0 1 0-5 0M3 13.5c.6-2.3 2.6-3.5 5-3.5s4.4 1.2 5 3.5"),
  agent: line("M3.5 5.5h9v7h-9zM8 5.5V3M6 8.5h.01M10 8.5h.01M1.5 8.5v2M14.5 8.5v2"),
  bell: line("M4 11.5V7a4 4 0 0 1 8 0v4.5l1.5 1h-11zM6.5 14h3"),
  relation: line("M5.5 3.5h-3v3M10.5 12.5h3v-3M2.5 3.5l5 5M13.5 12.5l-5-5"),
  blocked: line("M5.5 2.5h5l3 3v5l-3 3h-5l-3-3v-5zM5 11l6-6"),
  expand: line("M9.5 2.5h4v4M6.5 13.5h-4v-4M13.5 2.5L9 7M2.5 13.5L7 9"),
  archive: line("M2.5 3.5h11v3h-11zM3.5 6.5v7h9v-7M6.5 9h3"),
  snooze: line("M8 2.5a5.5 5.5 0 1 0 0 11a5.5 5.5 0 1 0 0-11M8 5v3.5l2.5 1.5"),
  sub: line("M4.5 2.5v6.5h7M9 6.5l2.5 2.5L9 11.5"),
  grip: line("M6 4h.01M10 4h.01M6 8h.01M10 8h.01M6 12h.01M10 12h.01"),
  copy: line("M5.5 5.5h8v8h-8zM10.5 5.5v-3h-8v8h3"),
  external: line("M9.5 2.5h4v4M13.5 2.5L8 8M11.5 9.5v4h-9v-9h4"),
};

export function Mark({ className = "mark" }: { className?: string }) {
  return (
    <svg className={className} viewBox="0 0 64 64" fill="currentColor" aria-hidden="true">
      <path d="M4 12L28 5Q42 1 48 16H24L16 24V40Q4 37 4 24Z" />
      <path d="M24 24H40V40H24Z" />
      <path d="M60 52L36 59Q22 63 16 48H40L48 40V24Q60 27 60 40Z" />
    </svg>
  );
}

export function Harness({ harness, size = 11 }: { harness: string | null | undefined; size?: number }) {
  const key = harnessIcon(harness ?? null);
  return (
    <svg
      className={`hicon h-${key}`}
      width={size}
      height={size}
      viewBox="0 0 24 24"
      role="img"
      aria-label={harness ?? "agent"}
      dangerouslySetInnerHTML={{ __html: ICON_PATHS[key]! }}
    />
  );
}

export type Glyph = Category | "review" | "blocked";

/** the glyph of a state: by category, with the needs-human started states split out */
export function glyphOf(s: Pick<WorkflowState, "id" | "category" | "needsHuman" | "name"> | undefined): Glyph {
  if (!s) return "backlog";
  if (s.category === "started" && s.needsHuman) return s.id === "blocked" || /block/i.test(s.name) ? "blocked" : "review";
  return s.category;
}

/**
 * workflow state as a square that fills as work moves: dashed for backlog, open for
 * todo, half for in progress, three quarters for review, solid for done
 */
export function StatusIcon({
  state,
  size = 14,
}: {
  state: Pick<WorkflowState, "id" | "category" | "needsHuman" | "name" | "color"> | undefined;
  size?: number;
}) {
  const g = glyphOf(state);
  const cls = `status st-${g}`;
  const box = { x: 2, y: 2, width: 12, height: 12 };
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" className={cls} role="img" aria-label={state?.name ?? "state"}>
      {g === "triage" ? (
        <>
          <path d="M8 1.6L14.4 8 8 14.4 1.6 8z" fill="none" stroke="currentColor" strokeWidth="1.5" />
          <path d="M8 5.5L10.5 8 8 10.5 5.5 8z" fill="currentColor" />
        </>
      ) : g === "backlog" ? (
        <rect {...box} fill="none" stroke="currentColor" strokeWidth="1.5" strokeDasharray="2.2 1.8" />
      ) : g === "completed" ? (
        <>
          <rect x="1.5" y="1.5" width="13" height="13" fill="currentColor" />
          <path d="M4.8 8.2l2.2 2.2 4.2-4.6" fill="none" stroke="var(--bg)" strokeWidth="1.6" strokeLinecap="square" />
        </>
      ) : g === "canceled" ? (
        <>
          <rect x="1.5" y="1.5" width="13" height="13" fill="currentColor" />
          <path d="M5.5 5.5l5 5M10.5 5.5l-5 5" fill="none" stroke="var(--bg)" strokeWidth="1.6" />
        </>
      ) : g === "blocked" ? (
        <>
          <rect {...box} fill="none" stroke="currentColor" strokeWidth="1.5" />
          <path d="M4.5 4.5h7v7z" fill="currentColor" />
        </>
      ) : (
        <>
          <rect {...box} fill="none" stroke="currentColor" strokeWidth="1.5" />
          {g === "started" && <rect x="4.5" y="8" width="7" height="3.5" fill="currentColor" />}
          {g === "review" && <rect x="4.5" y="6.2" width="7" height="5.3" fill="currentColor" />}
        </>
      )}
    </svg>
  );
}

/** priority as rising bars; urgent is a filled square with a bang */
export function PriorityIcon({ p, size = 14 }: { p: Priority; size?: number }) {
  const name = ["No priority", "Urgent", "High", "Medium", "Low"][p];
  if (p === 1)
    return (
      <svg width={size} height={size} viewBox="0 0 16 16" className="prio p1" role="img" aria-label={name}>
        <rect x="1.5" y="1.5" width="13" height="13" fill="currentColor" />
        <path d="M8 4.5v4.5M8 10.8v1" stroke="var(--bg)" strokeWidth="1.8" />
      </svg>
    );
  if (p === 0)
    return (
      <svg width={size} height={size} viewBox="0 0 16 16" className="prio p0" role="img" aria-label={name}>
        <path d="M2.5 8h2M7 8h2M11.5 8h2" stroke="currentColor" strokeWidth="1.5" />
      </svg>
    );
  const lit = p === 2 ? 3 : p === 3 ? 2 : 1;
  return (
    <svg width={size} height={size} viewBox="0 0 16 16" className={`prio p${p}`} role="img" aria-label={name}>
      {[0, 1, 2].map((k) => (
        <rect key={k} x={2 + k * 4.5} y={10 - k * 3.5} width="3" height={4 + k * 3.5} fill="currentColor" opacity={k < lit ? 1 : 0.25} />
      ))}
    </svg>
  );
}
