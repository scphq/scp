import type { Cond, WireFilter } from "./wire";

/** urgency order: urgent first, none last, so `lte high` is urgent or high */
export const URGENCY: Record<number, number> = { 1: 0, 2: 1, 3: 2, 4: 3, 0: 4 };
const PRIORITY_WORDS: Record<string, number> = { urgent: 1, high: 2, medium: 3, low: 4, none: 0 };

export interface FilterCtx {
  me: string;
  /** today as `YYYY-MM-DD` */
  today: string;
  get(field: string): unknown;
  /** whether the item, or the item named by `field`, is `id` or under it */
  under?(field: string, id: string): boolean;
}

const DAY = 86_400_000;

function relDate(v: string, today: string): string {
  if (v === "today") return today;
  const m = /^([+-])(\d+)([dw])$/.exec(v);
  if (!m) return v;
  const n = Number(m[2]) * (m[3] === "w" ? 7 : 1) * (m[1] === "-" ? -1 : 1);
  return new Date(Date.parse(today) + n * DAY).toISOString().slice(0, 10);
}

const PRINCIPAL_FIELDS = new Set(["owner", "agent", "creator", "members"]);

function norm(field: string, v: unknown, ctx: FilterCtx): unknown {
  if (v === "me" && PRINCIPAL_FIELDS.has(field)) return ctx.me;
  if (field === "priority" && typeof v === "string" && v in PRIORITY_WORDS) return PRIORITY_WORDS[v];
  if ((field === "due" || field === "start_on" || field === "target_on") && typeof v === "string") return relDate(v, ctx.today);
  return v;
}

function order(field: string, a: unknown, b: unknown): number | null {
  if (a === null || a === undefined || b === null || b === undefined) return null;
  if (field === "priority") return (URGENCY[a as number] ?? 9) - (URGENCY[b as number] ?? 9);
  if (typeof a === "number" && typeof b === "number") return a - b;
  return String(a).localeCompare(String(b));
}

function cond(c: Cond, ctx: FilterCtx): boolean {
  const raw = ctx.get(c.field);
  const list = Array.isArray(c.value) ? c.value.map((v) => norm(c.field, v, ctx)) : [norm(c.field, c.value, ctx)];
  const v = list[0];
  const many = Array.isArray(raw) ? (raw as unknown[]) : null;
  switch (c.op) {
    case "eq":
      return many ? many.includes(v) : raw === v || (raw == null && v == null);
    case "neq":
      return many ? !many.includes(v) : raw !== v;
    case "in":
      return many ? many.some((x) => list.includes(x)) : list.includes(raw ?? null);
    case "nin":
      return many ? !many.some((x) => list.includes(x)) : !list.includes(raw ?? null);
    case "null":
      return many ? many.length === 0 : raw == null;
    case "not_null":
      return many ? many.length > 0 : raw != null;
    case "has":
      if (c.field === "external") return !!many && many.some((x) => list.some((sys) => String(x).startsWith(`${String(sys)}:`)));
      return !!many && many.some((x) => list.includes(x));
    case "has_any":
      return !!many && many.some((x) => list.includes(x));
    case "has_all":
      return !!many && list.every((x) => many.includes(x));
    case "under":
      return list.some((id) => typeof id === "string" && (ctx.under?.(c.field, id) ?? raw === id));
    default: {
      const d = order(c.field, raw, v);
      if (d === null) return false;
      return c.op === "lt" ? d < 0 : c.op === "lte" ? d <= 0 : c.op === "gt" ? d > 0 : d >= 0;
    }
  }
}

export function evalFilter(f: WireFilter | null | undefined, ctx: FilterCtx): boolean {
  if (!f) return true;
  if ("and" in f) return f.and.every((x) => evalFilter(x, ctx));
  if ("or" in f) return f.or.some((x) => evalFilter(x, ctx));
  if ("not" in f) return !evalFilter(f.not, ctx);
  return cond(f, ctx);
}

/** the flat chip form the filter bar edits: field to the values any of which match */
export type Chips = Record<string, unknown[]>;

export function toFilter(chips: Chips): WireFilter | null {
  const conds: WireFilter[] = Object.entries(chips)
    .filter(([, vs]) => vs.length > 0)
    .map(([field, vs]) =>
      field === "labels" ? { field, op: "has_any", value: vs } : vs.length === 1 ? { field, op: "eq", value: vs[0] } : { field, op: "in", value: vs },
    );
  if (conds.length === 0) return null;
  return conds.length === 1 ? conds[0]! : { and: conds };
}

/** the chips of a filter the bar can show, or null when it needs the text form */
export function toChips(f: WireFilter | null): Chips | null {
  if (!f) return {};
  const parts = "and" in f ? f.and : [f];
  const chips: Chips = {};
  for (const p of parts) {
    if (!("field" in p)) return null;
    if (p.op === "eq" || p.op === "has") chips[p.field] = [p.value];
    else if ((p.op === "in" || p.op === "has_any") && Array.isArray(p.value)) chips[p.field] = p.value;
    else if (p.op === "null") chips[p.field] = [null];
    else return null;
  }
  return chips;
}
