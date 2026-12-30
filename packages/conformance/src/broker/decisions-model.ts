/**
 * A reference model of SPEC 7.14 decisions, derived from the spec text alone, and a seeded generator of command
 * sequences over three agents and the human (two connections of one endpoint). The generator leaves out what the
 * spec does not settle: an empty required text, a missing member, whitespace other than space, tab, CR and LF, the
 * cleaning of a choice's note, a reply without a choice from an agent that cannot name the decision, a credential
 * that only cleaning joins, an explicit `data_class: "public"`, and the order of two faults in one send, so each faulty
 * send carries one.
 */

export const AGENTS = ["a", "b", "c"] as const;
export type Agent = (typeof AGENTS)[number];
const HUMANS = ["human", "human2"] as const;
export type Who = Agent | (typeof HUMANS)[number];
/** a message by its index in {@link Model.asked}, or a literal id */
export type Ref = number | string;
export type Params = Record<string, unknown>;
export type Send = { op: "send"; by: Who; method: "ask" | "send"; params: Params; reply?: Ref };
export type Cmd = Send | { op: "list"; by: Who; params: Params; after?: Ref | undefined } | { op: "wait"; by: Who; ref: number };

export type Option = { id: string; label: string; effect?: string | undefined; recommended?: true | undefined };
export type Decision = { type: string; title: string; context?: string | undefined; options: Option[]; refs?: string[] | undefined };
export type Sent = { id: string; thread: string };
export type Answer = { reply: Sent; choice?: string | undefined; text: string };
/** a message an agent sent the human */
export type Asked = Sent & { asker: Agent; decision?: Decision | undefined; private?: true | undefined; answer?: Answer | undefined };

/** a refusal; a new message (`fresh`, its id and thread filled from the broker) or the stored one again; a listing; a wait */
export type Expected =
  | { error: string; message?: string | undefined }
  | { sent: Sent; fresh: boolean; ask: boolean }
  | { list: Asked[]; next: string | null }
  | { wait: Answer | undefined };

export const UNKNOWN = "msg_00000000000000000000000000";
const OPTION_ID = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const TYPE = /^[a-z][a-z0-9_-]{0,31}$/;
const BAD = /\u0000|[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;
// shortcut: the 7.8 kinds the generator plants, upgrade if it plants others
const SECRET = /sk-ant-[A-Za-z0-9_-]{20,}|(?:kre|kwt|scp)_[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{30,}/;
// section 7.9 control characters
const CONTROL =
  /[\u0000-\u0008\u000b\u000c\u000e-\u001f\u007f-\u009f\u00ad\u061c\u180e\u200b\u200e\u200f\u202a-\u202e\u2060-\u2064\u2066-\u206f\ufeff\ufff9-\ufffb\u{e0000}-\u{e007f}]/gu;
// the spec does not define whitespace; the generator uses only these four
const SPACE = /[ \t\n\r]+/g;

const multi = (s: string) => s.replace(CONTROL, "").replace(/^[ \t\n\r]+|[ \t\n\r]+$/g, "");
/** a one-line member: whitespace runs become one space first, then control characters go and the ends are trimmed */
const line = (s: string) => multi(s.replace(SPACE, " "));
const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const absent = (v: unknown) => v === undefined || v === null;
const isHuman = (who: Who) => who === "human" || who === "human2";

function badText(v: unknown): boolean {
  if (typeof v === "string") return BAD.test(v);
  if (Array.isArray(v)) return v.some(badText);
  return isObject(v) && Object.entries(v).some(([k, x]) => BAD.test(k) || badText(x));
}
const strings = (v: unknown): string[] =>
  typeof v === "string" ? [v] : Array.isArray(v) ? v.flatMap(strings) : isObject(v) ? Object.values(v).flatMap(strings) : [];

/** the stored form of a decision, or the code its first fault is refused with */
export function store(d: unknown): Decision | string {
  if (!isObject(d) || Object.keys(d).some((k) => !["type", "title", "context", "options", "refs"].includes(k))) return "invalid_params";
  if (!absent(d.type) && (typeof d.type !== "string" || !TYPE.test(d.type))) return "invalid_params";
  if (typeof d.title !== "string") return "invalid_params";
  const title = line(d.title);
  if (title.length > 200) return "too_large";
  if (!absent(d.context) && typeof d.context !== "string") return "invalid_params";
  const context = typeof d.context === "string" ? multi(d.context) : "";
  if (context.length > 4096) return "too_large";
  if (!Array.isArray(d.options) || d.options.length < 1 || d.options.length > 16) return "invalid_params";
  const options: Option[] = [];
  for (const o of d.options as unknown[]) {
    if (!isObject(o) || Object.keys(o).some((k) => !["id", "label", "effect", "recommended"].includes(k))) return "invalid_params";
    if (typeof o.id !== "string" || !OPTION_ID.test(o.id) || options.some((x) => x.id === o.id)) return "invalid_params";
    if (typeof o.label !== "string" || (!absent(o.effect) && typeof o.effect !== "string")) return "invalid_params";
    if (!absent(o.recommended) && typeof o.recommended !== "boolean") return "invalid_params";
    const label = line(o.label);
    const effect = typeof o.effect === "string" ? line(o.effect) : "";
    if (label.length > 200 || effect.length > 280) return "too_large";
    options.push({ id: o.id, label, effect: effect || undefined, recommended: o.recommended === true || undefined });
  }
  if (options.filter((o) => o.recommended).length > 1) return "invalid_params";
  if (!absent(d.refs) && (!Array.isArray(d.refs) || d.refs.length > 8 || d.refs.some((r) => typeof r !== "string"))) return "invalid_params";
  const refs = ((d.refs ?? []) as string[]).map(line);
  if (refs.some((r) => r.length > 512)) return "too_large";
  return { type: (d.type as string | null | undefined) ?? "choice", title, context: context || undefined, options, refs: refs.length ? refs : undefined };
}

/** the body the broker writes for a decision */
export function bodyOf(d: Decision): string {
  const options = d.options.map((o) => `- [${o.id}] ${o.label}${o.recommended ? " (recommended)" : ""}${o.effect ? ` - ${o.effect}` : ""}`);
  const refs = d.refs && `Refs: ${d.refs.join(", ")}`;
  return [d.title, d.context, `Options:\n${options.join("\n")}`, refs, "Answer with one option's id, or in your own words."]
    .filter((block) => block !== undefined)
    .join("\n\n");
}

const recipients = (to: unknown) =>
  (Array.isArray(to) ? to : [to]).map((t) => (t === "local/" ? "human" : typeof t === "string" ? t.replace(/^local\//, "") : "?"));
const only = (to: string[], who: string) => to.length === 1 && to[0] === who;
const fail = (error: string, message?: string): Expected => ({ error, message });

export class Model {
  readonly asked: Asked[] = [];
  private keys = new Map<string, { hash: string; sent: Sent }>();

  id(ref: Ref) {
    return typeof ref === "number" ? this.asked[ref]!.id : ref;
  }

  step(cmd: Cmd): Expected {
    if (cmd.op === "send") return this.send(cmd);
    if (cmd.op === "wait") {
      const asked = this.asked[cmd.ref]!;
      return cmd.by === asked.asker ? { wait: asked.answer } : fail("not_found");
    }
    const after = cmd.after === undefined ? undefined : this.id(cmd.after);
    const limit = Math.min(100, Math.max(1, Math.floor((cmd.params.limit as number | undefined) ?? 100)));
    const open = isHuman(cmd.by) ? this.asked.filter((a) => a.decision && !a.answer && (after === undefined || a.id > after)) : [];
    const list = open.sort((x, y) => (x.id < y.id ? -1 : 1)).slice(0, limit);
    return { list, next: list.at(-1)?.id ?? after ?? null };
  }

  private send(cmd: Send): Expected {
    const p = cmd.params;
    const sender = isHuman(cmd.by) ? "human" : (cmd.by as Agent);
    const kind = cmd.method === "ask" ? "request" : (p.kind ?? "message");
    const to = recipients(p.to);
    const target = typeof cmd.reply === "number" ? this.asked[cmd.reply] : undefined;
    const named = (t: Asked | undefined): t is Asked => !!t && (sender === "human" || sender === t.asker);
    if (("decision" in p || "choice" in p) && badText(p)) return fail("invalid_params");
    let decision: Decision | undefined;
    let answer: Omit<Answer, "reply"> | undefined;
    if ("decision" in p) {
      if (sender === "human" || kind !== "request" || "choice" in p || "body" in p || !only(to, "human")) return fail("invalid_params");
      const stored = store(p.decision);
      if (typeof stored === "string") return fail(stored);
      if (strings(p.decision).some((s) => SECRET.test(s))) return fail("secret_refused");
      decision = stored;
    } else if ("choice" in p) {
      if (typeof p.choice !== "string" || !OPTION_ID.test(p.choice) || ("body" in p && typeof p.body !== "string")) return fail("invalid_params");
      if (kind !== "reply" || cmd.reply === undefined) return fail("invalid_params");
      if (!named(target)) return fail("not_found");
      const option = target.decision?.options.find((o) => o.id === p.choice);
      if (!option || sender !== "human" || !only(to, target.asker)) return fail("invalid_params");
      if (SECRET.test(p.choice) || SECRET.test((p.body as string | undefined) ?? "")) return fail("secret_refused");
      answer = { choice: option.id, text: `[${option.id}] ${option.label}${p.body ? `\n\n${p.body}` : ""}` };
    } else if (cmd.reply !== undefined) {
      if (!named(target)) return fail("not_found");
      if (target.decision && (sender !== "human" || !only(to, target.asker))) return fail("invalid_params");
      if (SECRET.test(p.body as string)) return fail("secret_refused");
      if (target.decision) answer = { text: p.body as string };
    } else if (sender === "human" || !only(to, "human")) throw new Error("the generator sends plain messages only from an agent to the human");

    const hash = JSON.stringify([kind, [...to].sort(), p.body ?? null, cmd.reply ?? null, p.data_class ?? null, decision ?? null, p.choice ?? null]);
    const key = typeof p.client_id === "string" ? `${sender}\n${p.client_id}` : undefined;
    const kept = key === undefined ? undefined : this.keys.get(key);
    if (kept) return kept.hash === hash ? { sent: kept.sent, fresh: false, ask: cmd.method === "ask" } : fail("invalid_params");
    if (answer && target!.answer) return fail("invalid_params", "this decision is already answered");

    let sent: Sent;
    if (cmd.reply === undefined) {
      const asked: Asked = { id: "", thread: "", asker: sender as Agent, decision, private: p.data_class === "private" || undefined };
      this.asked.push(asked);
      sent = asked;
    } else {
      sent = { id: "", thread: "" };
      if (answer) target!.answer = { reply: sent, ...answer };
    }
    if (key) this.keys.set(key, { hash, sent });
    return { sent, fresh: true, ask: cmd.method === "ask" };
  }
}

/** mulberry32 */
export function rng(seed: number) {
  let s = seed >>> 0;
  const next = () => {
    s = (s + 0x6d2b79f5) >>> 0;
    let t = s;
    t = Math.imul(t ^ (t >>> 15), t | 1);
    t ^= t + Math.imul(t ^ (t >>> 7), t | 61);
    return ((t ^ (t >>> 14)) >>> 0) / 4294967296;
  };
  const int = (lo: number, hi: number) => lo + Math.floor(next() * (hi - lo + 1));
  return { next, int, chance: (p: number) => next() < p, pick: <T>(xs: readonly T[]): T => xs[int(0, xs.length - 1)]! };
}
type Rng = ReturnType<typeof rng>;

// no ':', '=', '-', '_' or '/': free text can then form neither a credential nor an address
const WORD = [..."abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789.,!?()'&<é中😀\u200d"];
const RUNS = [" ", "  ", "\t", "\n", " \r\n ", " \u0007 "];
const BREAKS = [" ", "\n", "\n\n", "\t", "  "];
const CONTROLS = ["\u0007", "\u007f", "\u009b", "\u00ad", "\u061c", "\u200b", "\u200e", "\u202e", "\u2060", "\u2066", "\ufff9", "\u{e0041}"];
const EDGES = [" ", "\n", "\t ", " \r\n"];
const BADS = ["\u0000", "\ud800", "\udc00"];
const KEYS = ["k0", "k1", "k2"];
const CREDENTIAL = `sk-ant-${"x".repeat(30)}`;

/**
 * a text whose cleaned length is 1 to `max` UTF-16 code units, or with `over` `max + 1`, of which a surrogate pair keeps it
 * within `max` code points. Near the limit only removable characters are added, so the cleaned length stays where it was built.
 */
function text(r: Rng, max: number, multiline = false, over = false): string {
  const exact = over || r.chance(0.1);
  const units = over ? max - 1 : exact ? r.int(max - 2, max) : r.int(1, Math.min(max, 24));
  const parts: string[] = [];
  for (let n = 0; n < units; ) {
    const c = r.pick(WORD);
    if (n + c.length > units) continue;
    parts.push(c);
    n += c.length;
  }
  if (!exact) for (let i = 1; i < parts.length - 1; i++) if (r.chance(0.2)) parts[i] = r.pick(multiline ? BREAKS : RUNS);
  if (over) parts.splice(r.int(0, parts.length), 0, "😀");
  if (r.chance(0.3)) parts.splice(r.int(0, parts.length), 0, r.pick(CONTROLS));
  if (r.chance(0.3)) parts.unshift(r.pick(EDGES));
  if (r.chance(0.3)) parts.push(r.pick(EDGES));
  return parts.join("");
}
const words = (r: Rng) => Array.from({ length: r.int(1, 4) }, () => Array.from({ length: r.int(1, 8) }, () => r.pick(WORD)).join("")).join(" ");

function identifier(r: Rng, first: string): string {
  for (;;) {
    let id = r.pick([...first]);
    for (let n = r.chance(0.05) ? 31 : r.int(0, 6); n > 0; n--) id += r.pick([..."abcdefghijklmnopqrstuvwxyz0123456789-_"]);
    if (!/(kre|kwt|scp)_|sk-|xox/.test(id)) return id;
  }
}
const optionId = (r: Rng) => identifier(r, "abcdefghijklmnopqrstuvwxyz0123456789");
const spare = (options: { id: unknown }[]) => {
  let i = 0;
  while (options.some((o) => o.id === `x${i}`)) i++;
  return `x${i}`;
};
const other = (r: Rng, agent: Agent) => r.pick(AGENTS.filter((a) => a !== agent));
const address = (r: Rng, agent: Agent) => r.pick<unknown>([`local/${agent}`, agent, [`local/${agent}`]]);

type D = Record<string, any>;
function decision(r: Rng): D {
  const ids = new Set<string>();
  for (let n = r.chance(0.1) ? 16 : r.int(1, 4); ids.size < n; ) ids.add(optionId(r));
  const options: D[] = [...ids].map((id) => {
    const o: D = { id, label: text(r, 200) };
    if (r.chance(0.3)) o.effect = r.chance(0.2) ? r.pick(["", null, "  "]) : text(r, 280);
    if (r.chance(0.2)) o.recommended = r.pick([false, null]);
    return o;
  });
  if (r.chance(0.4)) r.pick(options).recommended = true;
  const d: D = { title: text(r, 200), options };
  if (r.chance(0.3)) d.type = r.pick([null, "choice", identifier(r, "abcdefghijklmnopqrstuvwxyz")]);
  if (r.chance(0.4)) d.context = r.chance(0.15) ? r.pick(["", null, " \n "]) : text(r, 4096, true);
  if (r.chance(0.3)) d.refs = r.chance(0.2) ? r.pick([[], null]) : Array.from({ length: r.chance(0.2) ? 8 : r.int(1, 3) }, () => text(r, 512));
  return d;
}

/** each puts exactly one fault in a valid ask */
const ASK_FAULTS: ((r: Rng, d: D, c: Send) => void)[] = [
  (_, d) => (d.options = []),
  (_, d) => (d.options = Array.from({ length: 17 }, (_, i) => ({ id: `o${i}`, label: `o${i}` }))),
  (_, d) => {
    if (d.options.length < 2) d.options.push({ id: spare(d.options), label: "again" });
    d.options[1].id = d.options[0].id;
  },
  (r, d) => (r.pick(d.options as D[]).id = r.pick(["Bad", "-a", "_a", "a b", "a".repeat(33), ""])),
  (_, d) => {
    if (d.options.length < 2) d.options.push({ id: spare(d.options), label: "second" });
    d.options[0].recommended = d.options[1].recommended = true;
  },
  (r, d) => (r.pick(d.options as D[]).recommended = r.pick(["yes", 1, 0])),
  (r, d) => (d[r.pick(["extra", "Title", "choice"])] = r.pick([true, "x", 1])),
  (r, d) => (r.pick(d.options as D[])[r.pick(["extra", "Label", "la\u0000bel"])] = "x"),
  (r, d) => (d.title = r.pick([5, true, ["t"], {}])),
  (r, d) => (d.context = r.pick([5, ["c"]])),
  (r, d) => (d.options = r.pick(["x", {}, 5])),
  (r, d) => (d.options[0] = r.pick([5, "x", []])),
  (r, d) => (r.pick(d.options as D[]).label = r.pick([5, false])),
  (r, d) => (r.pick(d.options as D[]).effect = r.pick([5, ["e"]])),
  (r, d) => (d.refs = r.pick([[5], [["r"]], "r", 5, {}])),
  (_, d) => (d.refs = Array.from({ length: 9 }, (_, i) => `r${i}`)),
  (r, d) => (d.type = r.pick([5, true, "Plan", "1a", "a".repeat(33), "", "a b"])),
  (r, _, c) => (c.params.decision = r.pick(["pick one", 5, [], true])),
  (r, d) => (d.title = text(r, 200, false, true)),
  (r, d) => (d.context = text(r, 4096, true, true)),
  (r, d) => (r.pick(d.options as D[]).label = text(r, 200, false, true)),
  (r, d) => (r.pick(d.options as D[]).effect = text(r, 280, false, true)),
  (r, d) => (d.refs = [...(d.refs ?? []).slice(0, 7), text(r, 512, false, true)]),
  (r, d) => {
    const bad = r.pick(BADS);
    const field = r.pick(["title", "context", "label", "ref"]);
    if (field === "title") d.title += bad;
    else if (field === "context") d.context = `${words(r)}${bad}`;
    else if (field === "label") r.pick(d.options as D[]).label += bad;
    else d.refs = [`${words(r)}${bad}`];
  },
  (r, _, c) => (c.params[r.pick(["thread", "client_id"])] = `x${r.pick(BADS)}`),
  (r, d) => {
    const field = r.pick(["title", "context", "label", "effect", "ref"]);
    if (field === "title") d.title = `use ${CREDENTIAL}`;
    else if (field === "context") d.context = CREDENTIAL;
    else if (field === "label") r.pick(d.options as D[]).label = CREDENTIAL;
    else if (field === "effect") r.pick(d.options as D[]).effect = CREDENTIAL;
    else d.refs = [`ghp_${"a".repeat(36)}`];
  },
  (_, d) => (d.type = `scp_${"a".repeat(20)}`),
  (r, d) => (r.pick(d.options as D[]).id = `kre_${"a".repeat(20)}`),
  (r, _, c) => (c.params.to = r.pick(["local/b", "b", "local/nobody", ["local/", "b"], ["local/", "local/"]])),
  (_, __, c) => (c.params.body = "and a body"),
  (_, __, c) => (c.params.choice = "x"),
  (r, _, c) => {
    c.method = "send";
    if (r.chance(0.5)) c.params.kind = "message";
    else delete c.params.kind;
  },
  (r, _, c) => (c.by = r.pick(HUMANS)),
];

/** each puts exactly one fault in a valid reply to a decision */
const REPLY_FAULTS: ((r: Rng, c: Send, t: Asked & { decision: Decision }) => void)[] = [
  (_, c, t) => (c.params.choice = spare(t.decision.options)),
  (r, c) => (c.params.choice = r.pick(["Bad!", "", "a".repeat(33), "a b", "-a"])),
  (r, c) => (c.params.choice = r.pick([5, true])),
  (r, c, t) => {
    c.params.choice ??= r.pick(t.decision.options).id;
    c.params.body = r.pick([5, false]);
  },
  (r, c, t) => {
    c.params.choice ??= r.pick(t.decision.options).id;
    c.params.body = `${words(r)}${r.pick(BADS)}`;
  },
  (_, c) => (c.params.body = `use ${CREDENTIAL}`),
  (r, c, t) => (c.params.to = r.pick<unknown>([address(r, other(r, t.asker)), "local/nobody", [`local/${t.asker}`, `local/${other(r, t.asker)}`]])),
  (r, c, t) => {
    c.params.choice ??= r.pick(t.decision.options).id;
    c.params.kind = "message";
  },
  (r, c, t) => {
    c.by = t.asker;
    c.params.to = r.pick(["local/", `local/${t.asker}`]);
  },
  (r, c, t) => {
    c.by = other(r, t.asker);
    c.params.choice ??= r.pick(t.decision.options).id;
  },
];

function ask(r: Rng, by: Agent): Send {
  const d = decision(r);
  const c: Send = { op: "send", by, method: r.chance(0.7) ? "ask" : "send", params: { to: r.pick<unknown>(["local/", ["local/"]]), decision: d } };
  if (c.method === "send") c.params.kind = "request";
  if (r.chance(0.2)) c.params.data_class = "private";
  if (r.chance(0.3)) c.params.client_id = r.pick(KEYS);
  if (r.chance(0.5)) r.pick(ASK_FAULTS)(r, d, c);
  return c;
}

function reply(r: Rng, m: Model): Send {
  const decisions = m.asked.flatMap((a, i) => (a.decision ? [i] : []));
  const open = decisions.filter((i) => !m.asked[i]!.answer);
  const roll = r.next();
  const ref: Ref =
    roll < 0.05 ? UNKNOWN : roll < 0.15 || !decisions.length ? r.int(0, m.asked.length - 1) : r.pick(open.length && r.chance(0.7) ? open : decisions);
  const target = typeof ref === "number" ? m.asked[ref] : undefined;
  const c: Send = { op: "send", by: r.pick(HUMANS), method: "send", params: { to: address(r, target?.asker ?? r.pick(AGENTS)), kind: "reply" }, reply: ref };
  const options = target?.decision?.options ?? [];
  if (options.length && r.chance(0.75)) {
    c.params.choice = r.pick(options).id;
    if (r.chance(0.4)) c.params.body = words(r);
  } else c.params.body = words(r);
  if (r.chance(0.3)) c.params.client_id = r.pick(KEYS);
  if (target?.decision && r.chance(0.3)) r.pick(REPLY_FAULTS)(r, c, target as Asked & { decision: Decision });
  else if (target && !target.decision && r.chance(0.3)) c.params.choice = optionId(r);
  return c;
}

/** the same send again, as is, with another form of the same address or request, or changed */
function retry(r: Rng, prev: Send): Send {
  const c: Send = { ...prev, params: structuredClone(prev.params) };
  const p = c.params;
  if (isHuman(c.by)) c.by = r.pick(HUMANS);
  const variant = r.int(0, 3);
  if (variant === 1) {
    const to = Array.isArray(p.to) && p.to.length === 1 ? p.to[0] : p.to;
    if (to === "local/") p.to = r.pick<unknown>(["local/", ["local/"]]);
    else if (typeof to === "string" && (AGENTS as readonly string[]).includes(to.replace(/^local\//, "")))
      p.to = address(r, to.replace(/^local\//, "") as Agent);
  } else if (variant === 2) {
    if (isObject(p.decision) && typeof p.decision.title === "string") p.decision.title = ` ${p.decision.title}\n`;
    if (c.method === "ask") [c.method, p.kind] = ["send", "request"];
    else if (p.kind === "request") [c.method, p.kind] = ["ask", undefined];
    if (p.kind === undefined) delete p.kind;
  } else if (variant === 3) {
    if (typeof p.choice === "string") p.choice = r.chance(0.5) ? "x0" : optionId(r);
    else if (isObject(p.decision) && r.chance(0.3)) p.data_class = p.data_class === "private" ? undefined : "private";
    else if (isObject(p.decision)) p.decision.title = words(r);
    else p.body = words(r);
  }
  return c;
}

/** a command generator for one seed; it reads the model's state, never a broker's */
export function generator(seed: number) {
  const r = rng(seed);
  const keyed: Send[] = [];
  const next = (m: Model): Cmd => {
    const roll = r.next();
    const decisions = m.asked.flatMap((a, i) => (a.decision ? [i] : []));
    if (!m.asked.length || roll < 0.3) return ask(r, r.pick(AGENTS));
    if (roll < 0.36) {
      const plain: Send = { op: "send", by: r.pick(AGENTS), method: r.chance(0.5) ? "ask" : "send", params: { to: "local/", body: words(r) } };
      if (r.chance(0.3)) plain.params.client_id = r.pick(KEYS);
      return plain;
    }
    if (roll < 0.66) return reply(r, m);
    if (roll < 0.8) {
      const after = r.chance(0.5) ? undefined : r.chance(0.6) ? r.int(0, m.asked.length - 1) : r.pick(["msg_", "msg_zzzzzzzzz"]);
      const limit = r.chance(0.4) ? undefined : r.pick([1, 2, 3, 0, -1, 1.5, 2.9, 0.5, 100, 101, 1000]);
      return { op: "list", by: r.chance(0.8) ? r.pick(HUMANS) : r.pick(AGENTS), params: limit === undefined ? {} : { limit }, after };
    }
    if (roll < 0.88 && decisions.length) {
      const ref = r.pick(decisions);
      return { op: "wait", by: r.chance(0.8) ? m.asked[ref]!.asker : r.pick<Who>([...AGENTS, ...HUMANS]), ref };
    }
    if (keyed.length) return retry(r, r.pick(keyed));
    return ask(r, r.pick(AGENTS));
  };
  return (m: Model): Cmd => {
    const cmd = next(m);
    if (cmd.op === "send" && typeof cmd.params.client_id === "string") keyed.push(cmd);
    return cmd;
  };
}
