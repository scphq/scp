/**
 * A reference model of SPEC 7.14 decisions, derived from the spec text alone, a seeded generator of command sequences over
 * three agents and the human (two connections of one endpoint), and the view of each answer the test compares whole.
 *
 * Not settled by the spec, so never generated, and where the model would have to choose it throws instead:
 * - the code for a required text (title, label, ref) that cleans to nothing: 7.14 asks for 1 to N characters but names
 *   `too_large` only for a text over its length; likewise a decision missing `title` or `options`;
 * - what counts as whitespace in 7.14's cleaning. VT, FF, U+001C to U+001F, NEL and U+FEFF are 7.9 control characters and
 *   whitespace by some definitions, so in a one-line member, where whitespace becomes one space before controls go, they
 *   either become a space or vanish. The generator puts them only in `context` and notes, and other whitespace (NBSP and
 *   the like) nowhere;
 * - a reply without a choice to a decision from an agent that cannot name it: 7.14 refuses any reply to a decision not from
 *   its human `invalid_params` at check 3a, 7.3 check 12 refuses an unnamed `reply_to` `not_found`;
 * - whether credentials are scanned before or after cleaning, so no credential is split by a removable character;
 * - the order of two faults inside check 3a, so each faulty send carries one.
 *
 * Settled by 7.14 but not covered: expiry and purge, closing with the asker's incarnation, takeover and merge, answering
 * after the sweep removed the delivery, the `publish` refusal, stored values that count as none, the judge, scope and
 * policy, receipts, a hub ignoring both members, and the mixed version rules.
 */

export const AGENTS = ["a", "b", "c"] as const;
export type Agent = (typeof AGENTS)[number];
const HUMANS = ["human", "human2"] as const;
export type Who = Agent | (typeof HUMANS)[number];
/** a message by its index in {@link Model.asked}, or a literal id */
export type Ref = number | string;
export type Params = Record<string, unknown>;
export type Send = { op: "send"; by: Who; method: "ask" | "send"; params: Params; reply?: Ref };
export type Cmd = Send | { op: "list"; by: Who; params: Params; after?: Ref | undefined } | { op: "wait"; by: Who; ref: number } | { op: "inbox"; ref: number };

export type Option = { id: string; label: string; effect?: string | undefined; recommended?: true | undefined };
export type Decision = { type: string; title: string; context?: string | undefined; options: Option[]; refs?: string[] | undefined };
/** a stored message; its id, thread and deliveries are filled from the broker's first answer */
export type Sent = { id: string; thread: string; deliveries?: unknown };
export type Answer = { reply: Sent; choice?: string | undefined; text: string };
/** a message an agent sent the human; `seq` is the human's delivery */
export type Asked = Sent & {
  asker: Agent;
  kind: string;
  replyTo?: string | undefined;
  decision?: Decision | undefined;
  dataClass: string;
  mime: string;
  ttl: number;
  requireReply?: true | undefined;
  seq?: number | undefined;
  answer?: Answer | undefined;
};

/** a refusal; a stored message (`fresh`, or the earlier one again); a listing; a wait; the human's delivery of a decision */
export type Expected =
  | { error: string; message?: string | undefined }
  | { sent: Sent; fresh: boolean; ask: boolean; to: string; thread?: string | undefined; asked?: Asked | undefined }
  | { list: Asked[]; next: string | null }
  | { wait: Asked }
  | { inbox: Asked };

/** a well-formed id (section 7.2) no broker issues: its time part is the epoch */
export const UNKNOWN = `msg_${"0".repeat(25)}`;
const OPTION_ID = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const TYPE = /^[a-z][a-z0-9_-]{0,31}$/;
const BAD = /\u0000|[\ud800-\udbff](?![\udc00-\udfff])|(?<![\ud800-\udbff])[\udc00-\udfff]/;
// shortcut: the 7.8 kinds the generator plants, upgrade if it plants others
const SECRET = /sk-ant-[A-Za-z0-9_-]{20,}|(?:kre|kwt|scp)_[A-Za-z0-9_-]{16,}|gh[pousr]_[A-Za-z0-9]{30,}/;
const range = (from: number, to: number) => Array.from({ length: to - from + 1 }, (_, i) => String.fromCodePoint(from + i));
/** section 7.9 control characters, one list per class the section names */
const CLASSES = [
  [...range(0, 8), "\u000b", "\u000c", ...range(0x0e, 0x1f)],
  range(0x7f, 0x9f),
  ["\u00ad"],
  ["\u061c"],
  ["\u180e"],
  ["\u200b"],
  ["\u200e", "\u200f"],
  [...range(0x202a, 0x202e), ...range(0x2066, 0x2069)],
  range(0x2060, 0x2064),
  range(0x206a, 0x206f),
  ["\ufeff"],
  range(0xfff9, 0xfffb),
  ["\u{e0001}", ...range(0xe0020, 0xe007f)],
];
const CONTROL = new RegExp(`[${CLASSES.flat().join("")}]`, "gu");
// whitespace by some definition; 7.14 does not say which
const MAYBE_SPACE = ["\u000b", "\u000c", ...range(0x1c, 0x1f), "\u0085", "\ufeff"];
const SPACE = /[ \t\n\r]+/g;

const multi = (s: string) => s.replace(CONTROL, "").replace(/^[ \t\n\r]+|[ \t\n\r]+$/g, "");
/** a one-line member: whitespace runs become one space first, then control characters go and the ends are trimmed */
const line = (s: string) => multi(s.replace(SPACE, " "));
const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
const absent = (v: unknown) => v === undefined || v === null;
const isHuman = (who: Who) => who === "human" || who === "human2";
const gap = (what: string): never => {
  throw new Error(`the spec does not settle ${what}; the generator must not send it`);
};

function badText(v: unknown): boolean {
  if (typeof v === "string") return BAD.test(v);
  if (Array.isArray(v)) return v.some(badText);
  return isObject(v) && Object.entries(v).some(([k, x]) => BAD.test(k) || badText(x));
}
const strings = (v: unknown): string[] =>
  typeof v === "string" ? [v] : Array.isArray(v) ? v.flatMap(strings) : isObject(v) ? Object.values(v).flatMap(strings) : [];
/** a one-line required text, cleaned */
const required = (s: string) => line(s) || gap("the code for a required text that cleans to nothing");

/** the stored form of a decision, or the code its first fault is refused with */
export function store(d: unknown): Decision | string {
  if (!isObject(d) || Object.keys(d).some((k) => !["type", "title", "context", "options", "refs"].includes(k))) return "invalid_params";
  if (absent(d.title) || absent(d.options)) gap("a decision missing a required member");
  if (!absent(d.type) && (typeof d.type !== "string" || !TYPE.test(d.type))) return "invalid_params";
  if (typeof d.title !== "string") return "invalid_params";
  const title = required(d.title);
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
    const label = required(o.label);
    const effect = typeof o.effect === "string" ? line(o.effect) : "";
    if (label.length > 200 || effect.length > 280) return "too_large";
    options.push({ id: o.id, label, effect: effect || undefined, recommended: o.recommended === true || undefined });
  }
  if (options.filter((o) => o.recommended).length > 1) return "invalid_params";
  if (!absent(d.refs) && (!Array.isArray(d.refs) || d.refs.length > 8 || d.refs.some((r) => typeof r !== "string"))) return "invalid_params";
  const refs = ((d.refs ?? []) as string[]).map(required);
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

/** section 6.3: `me/` is `local/`, a bare handle is a local agent */
const recipients = (to: unknown) =>
  (Array.isArray(to) ? to : [to]).map((t) => (typeof t !== "string" ? "?" : t === "local/" || t === "me/" ? "human" : t.replace(/^(local|me)\//, "")));
const only = (to: string[], who: string) => to.length === 1 && to[0] === who;
const fail = (error: string, message?: string): Expected => ({ error, message });

export class Model {
  readonly asked: Asked[] = [];
  private keys = new Map<string, { hash: string; sent: Sent; asked?: Asked | undefined }>();

  id(ref: Ref) {
    return typeof ref === "number" ? this.asked[ref]!.id : ref;
  }

  step(cmd: Cmd): Expected {
    if (cmd.op === "send") return this.send(cmd);
    if (cmd.op === "inbox") return { inbox: this.asked[cmd.ref]! };
    // section 7.12
    if (cmd.op === "wait") {
      const asked = this.asked[cmd.ref]!;
      return cmd.by === asked.asker ? { wait: asked } : fail("not_found");
    }
    // section 7.14, Listing
    const after = cmd.after === undefined ? undefined : this.id(cmd.after);
    const limit = Math.min(100, Math.max(1, Math.floor((cmd.params.limit as number | undefined) ?? 100)));
    const open = isHuman(cmd.by) ? this.asked.filter((a) => a.decision && !a.answer && (after === undefined || a.id > after)) : [];
    const list = open.sort((x, y) => (x.id < y.id ? -1 : 1)).slice(0, limit);
    return { list, next: list.at(-1)?.id ?? after ?? null };
  }

  private send(cmd: Send): Expected {
    const p = cmd.params;
    const sender = isHuman(cmd.by) ? "human" : (cmd.by as Agent);
    const kind = cmd.method === "ask" ? "request" : ((p.kind as string | undefined) ?? "message");
    const to = recipients(p.to);
    const parent = cmd.reply === undefined ? undefined : this.id(cmd.reply);
    const target = parent === undefined ? undefined : this.asked.find((a) => a.id === parent);
    const named = !!target && (sender === "human" || sender === target.asker);
    // section 7.3 check 3a, as section 7.14 states it
    if (("decision" in p || "choice" in p) && badText(p)) return fail("invalid_params");
    let decision: Decision | undefined;
    let body = p.body as string | undefined;
    let choice: string | undefined;
    if ("decision" in p) {
      if (sender === "human" || kind !== "request" || "choice" in p || "body" in p || !only(to, "human")) return fail("invalid_params");
      const stored = store(p.decision);
      if (typeof stored === "string") return fail(stored);
      if (strings(p.decision).some((s) => SECRET.test(s))) return fail("secret_refused");
      decision = stored;
      body = bodyOf(stored);
    } else if ("choice" in p) {
      if (typeof p.choice !== "string" || !OPTION_ID.test(p.choice) || ("body" in p && typeof p.body !== "string")) return fail("invalid_params");
      if (kind !== "reply" || parent === undefined) return fail("invalid_params");
      if (!named) return fail("not_found");
      const option = target.decision?.options.find((o) => o.id === p.choice);
      if (!option || sender !== "human" || !only(to, target.asker)) return fail("invalid_params");
      if (SECRET.test(p.choice) || SECRET.test(body ?? "")) return fail("secret_refused");
      choice = option.id;
      body = `[${option.id}] ${option.label}${body ? `\n\n${body}` : ""}`;
    } else {
      // section 7.6: a reply is a send with kind reply
      if (kind === "reply" && target?.decision) {
        if (!named) gap("a reply without a choice to a decision from an agent that cannot name it");
        if (sender !== "human" || !only(to, target.asker)) return fail("invalid_params");
      }
      if (sender === "human" ? parent === undefined : !only(to, "human")) throw new Error("the generator sends only between an agent and the human");
      if (SECRET.test(body ?? "")) return fail("secret_refused");
    }
    // section 7.3 check 12
    if (parent !== undefined && !named) return fail("not_found");

    // section 7.7, over the body check 3a wrote, at check 16
    const hash = JSON.stringify([
      kind,
      [...to].sort(),
      body ?? null,
      p.thread ?? null,
      parent ?? null,
      p.data_class ?? "public",
      p.mime ?? "text/markdown",
      p.ttl_s ?? 604800,
      p.require_reply === true,
      decision ?? null,
      choice ?? null,
    ]);
    const key = typeof p.client_id === "string" ? `${sender}\n${p.client_id}` : undefined;
    const kept = key === undefined ? undefined : this.keys.get(key);
    const delivered = to[0] === "human" ? "local/" : `local/${to[0]}`;
    if (kept) {
      if (kept.hash !== hash) return fail("invalid_params");
      return { sent: kept.sent, fresh: false, ask: cmd.method === "ask", to: delivered, thread: kept.sent.thread, asked: kept.asked };
    }
    // section 7.14, Answers, at check 22; section 7.12 returns the first reply
    const answers = sender === "human" && kind === "reply" && !!target && only(to, target.asker);
    if (answers && target.decision && target.answer) return fail("invalid_params", "this decision is already answered");

    // section 7.5
    const thread = target?.thread ?? (p.thread as string | undefined);
    const sent: Sent = { id: "", thread: thread ?? "" };
    let asked: Asked | undefined;
    if (sender !== "human") {
      asked = {
        ...sent,
        asker: sender,
        kind,
        replyTo: parent,
        decision,
        dataClass: (p.data_class as string | undefined) ?? "public",
        mime: (p.mime as string | undefined) ?? "text/markdown",
        ttl: (p.ttl_s as number | undefined) ?? 604800,
        requireReply: p.require_reply === true || undefined,
      };
      this.asked.push(asked);
    } else if (answers && !target.answer) target.answer = { reply: sent, choice, text: body ?? "" };
    if (key) this.keys.set(key, { hash, sent: asked ?? sent, asked });
    return { sent: asked ?? sent, fresh: true, ask: cmd.method === "ask", to: delivered, thread, asked };
  }
}

/** markers for a valid id and a new thread no broker has issued before; no wire value equals them */
export const NEW_ID = { new: "id" };
export const NEW_THREAD = { new: "thread" };

/** the fields of a message an agent sent the human, as sections 7.2 and 7.14 define them */
export function envelope(a: Asked, seq?: number) {
  return {
    id: a.id,
    thread: a.thread,
    reply_to: a.replyTo ?? null,
    kind: a.kind,
    from: `local/${a.asker}`,
    to: "local/",
    body: { text: a.decision ? bodyOf(a.decision) : undefined, mime: a.mime },
    data_class: a.dataClass,
    ttl: a.ttl,
    require_reply: a.requireReply,
    decision: a.decision,
    choice: undefined,
    seq,
  };
}
/** section 7.12: the first reply from the human, in the asked message's thread */
const replied = (a: Asked) =>
  a.answer
    ? {
        reply: {
          id: a.answer.reply.id,
          thread: a.thread,
          reply_to: a.id,
          kind: "reply",
          from: "local/",
          to: `local/${a.asker}`,
          choice: a.answer.choice,
          body: a.answer.text,
        },
      }
    : { pending: true };

/** what the broker must answer, in the shape the test reads its answer into */
export function want(e: Expected): unknown {
  // section 5.5
  if ("error" in e) return { error: e.error, rpc: e.error === "invalid_params" ? -32602 : -32000, message: e.message };
  if ("sent" in e) {
    const wait = e.ask ? (e.fresh ? { pending: true } : replied(e.asked!)) : {};
    if (e.fresh) return { id: NEW_ID, thread: e.thread ?? NEW_THREAD, deliveries: [e.to], ...wait };
    return { id: e.sent.id, thread: e.sent.thread, deliveries: e.sent.deliveries, duplicate: true, ...wait };
  }
  if ("list" in e) return { decisions: e.list.map((a) => envelope(a)), next: e.next };
  if ("inbox" in e) return { messages: [envelope(e.inbox, e.inbox.seq)] };
  return replied(e.wait);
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
// U+0000 is refused, so never planted
const PLANTED = CLASSES.map((c) => c.filter((x) => x !== "\u0000"));
const ONE_LINE = PLANTED.map((c) => c.filter((x) => !MAYBE_SPACE.includes(x))).filter((c) => c.length);
const control = (r: Rng, multiline: boolean) => r.pick(r.pick(multiline ? PLANTED : ONE_LINE));
const EDGES = [" ", "\n", "\t ", " \r\n"];
const BADS = ["\u0000", "\ud800", "\udc00"];
const CREDENTIAL = `sk-ant-${"x".repeat(30)}`;
// shortcut: the me/ and bare forms of section 6.3 go only where no envelope is read, since both brokers copy the form into
// the envelope's to (the todo in human-address.test.ts); send them everywhere once that passes
const HUMAN = ["local/", ["local/"]];
const ALIASED = [...HUMAN, "me/"];
const aliased = (r: Rng, agent: Agent) => r.pick<unknown>([`local/${agent}`, agent, `me/${agent}`]);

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
  if (r.chance(0.3)) parts.splice(r.int(0, parts.length), 0, control(r, multiline));
  if (r.chance(0.3)) parts.unshift(r.pick(EDGES));
  if (r.chance(0.3)) parts.push(r.pick(EDGES));
  return parts.join("");
}
const words = (r: Rng) => Array.from({ length: r.int(1, 4) }, () => Array.from({ length: r.int(1, 8) }, () => r.pick(WORD)).join("")).join(" ");
/** a choice's note: section 7.14 appends the sender's body as it is when it is not empty */
const note = (r: Rng) => {
  const roll = r.next();
  return roll < 0.6
    ? words(r)
    : roll < 0.7
      ? ""
      : roll < 0.8
        ? r.pick([" ", "\n", " \t"])
        : `${r.pick(EDGES)}${words(r)}${control(r, true)}${words(r)}${r.pick(EDGES)}`;
};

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
const address = (r: Rng, agent: Agent) => r.pick<unknown>([`local/${agent}`, [`local/${agent}`]]);

/** the members of the section 7.7 key a send may set besides its content, some at their defaults */
function extras(r: Rng, c: Send, m: Model) {
  const p = c.params;
  const roll = r.next();
  if (roll < 0.2) p.data_class = "private";
  else if (roll < 0.4) p.data_class = "public";
  if (r.chance(0.15)) p.ttl_s = r.pick([3600, 86400, 604800]);
  if (r.chance(0.15)) p.mime = r.pick(["text/plain", "text/markdown"]);
  if (c.reply !== undefined || isHuman(c.by)) return;
  if (r.chance(0.15) && (c.method === "ask" || p.kind === "request")) p.require_reply = true;
  const own = m.asked.flatMap((a, i) => (a.asker === c.by ? [i] : []));
  // a parent the agent can name, or now and then one it cannot
  if (m.asked.length && r.chance(0.15)) c.reply = own.length && r.chance(0.8) ? r.pick(own) : r.int(0, m.asked.length - 1);
  else if (r.chance(0.15)) p.thread = `topic-${c.by}-${r.int(0, 1)}`;
}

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
  (r, d) => (d.type = r.pick([5, true, "Plan", "1a", "9", "a".repeat(33), "", "a b"])),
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
  // a key of the send itself, which no other rule refuses
  (r, _, c) => (c.params[r.pick(["thread", "client_id", "\u0000", "x\ud800"])] = `x${r.pick(BADS)}`),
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
  (r, _, c) => (c.params.to = r.pick(["local/b", "b", "me/b", "local/nobody", ["local/", "b"], ["local/", "local/"], ["local/", "me/"]])),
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
  (r, c) => {
    if (r.chance(0.5)) delete c.params.choice;
    c.params.body = `use ${CREDENTIAL}`;
  },
  (r, c, t) => (c.params.to = r.pick<unknown>([aliased(r, other(r, t.asker)), "local/nobody", [`local/${t.asker}`, `local/${other(r, t.asker)}`]])),
  (r, c, t) => {
    c.params.choice ??= r.pick(t.decision.options).id;
    c.params.kind = "message";
  },
  (r, c, t) => {
    c.by = t.asker;
    c.params.to = r.pick(["local/", "me/", `local/${t.asker}`]);
  },
  (r, c, t) => {
    c.by = other(r, t.asker);
    c.params.choice ??= r.pick(t.decision.options).id;
  },
];

/** a fresh client_id mostly, so a retry meets its own stored send; now and then one already used */
type Key = () => string;

function ask(r: Rng, by: Agent, m: Model, key: Key): Send {
  const d = decision(r);
  const c: Send = { op: "send", by, method: r.chance(0.7) ? "ask" : "send", params: { to: r.pick(HUMAN), decision: d } };
  if (c.method === "send") c.params.kind = "request";
  extras(r, c, m);
  if (r.chance(0.3)) c.params.client_id = key();
  if (r.chance(0.5)) r.pick(ASK_FAULTS)(r, d, c);
  return c;
}

function plain(r: Rng, by: Agent, m: Model, key: Key): Send {
  const c: Send = { op: "send", by, method: r.chance(0.5) ? "ask" : "send", params: { to: r.pick(ALIASED), body: words(r) } };
  extras(r, c, m);
  if (r.chance(0.3)) c.params.client_id = key();
  return c;
}

function reply(r: Rng, m: Model, key: Key): Send {
  const decisions = m.asked.flatMap((a, i) => (a.decision ? [i] : []));
  const open = decisions.filter((i) => !m.asked[i]!.answer);
  const roll = r.next();
  const index = roll < 0.15 || !decisions.length ? r.int(0, m.asked.length - 1) : r.pick(open.length && r.chance(0.7) ? open : decisions);
  const target = roll < 0.05 ? undefined : m.asked[index];
  // the same parent by index or by its literal id, or an id no broker issued
  const ref: Ref = !target ? UNKNOWN : r.chance(0.2) ? target.id : index;
  const c: Send = { op: "send", by: r.pick(HUMANS), method: "send", params: { to: address(r, target?.asker ?? r.pick(AGENTS)), kind: "reply" }, reply: ref };
  const options = target?.decision?.options ?? [];
  if (options.length && r.chance(0.75)) {
    c.params.choice = r.pick(options).id;
    if (r.chance(0.4)) c.params.body = note(r);
  } else c.params.body = words(r);
  extras(r, c, m);
  if (r.chance(0.3)) c.params.client_id = key();
  if (target?.decision && r.chance(0.3)) r.pick(REPLY_FAULTS)(r, c, target as Asked & { decision: Decision });
  else if (target?.decision && r.chance(0.1)) {
    // section 7.6: not a reply, so it answers nothing
    delete c.params.choice;
    c.params.kind = r.pick(["message", "request"]);
    c.params.body = words(r);
    // no envelope of it is read, so it may name the asker by any form
    c.params.to = aliased(r, target.asker);
  } else if (target && !target.decision && r.chance(0.3)) c.params.choice = optionId(r);
  return c;
}

/** with one of the members section 7.7 hashes changed, or its stored form or default spelled another way */
function retry(r: Rng, prev: Send, m: Model): Send {
  const c: Send = { ...prev, params: structuredClone(prev.params) };
  const p = c.params;
  const d = isObject(p.decision) && Array.isArray(p.decision.options) && isObject(p.decision.options[0]) ? (p.decision as D) : undefined;
  const target = typeof c.reply === "number" ? m.asked[c.reply] : undefined;
  if (isHuman(c.by)) c.by = r.pick(HUMANS);
  // an agent's send stays one to the human, or one section 7.14 refuses
  const toHuman = isHuman(c.by) || only(recipients(p.to), "human");
  const flip = (k: string, v: unknown) => {
    if (p[k] === undefined) p[k] = v;
    else delete p[k];
  };
  const variant = r.int(0, 3);
  if (variant === 1) {
    const to = Array.isArray(p.to) && p.to.length === 1 ? p.to[0] : p.to;
    const agent = typeof to === "string" ? to.replace(/^(local|me)\//, "") : "";
    if (to === "local/" || to === "me/") p.to = r.pick(d ? HUMAN : ALIASED);
    else if ((AGENTS as readonly string[]).includes(agent)) p.to = address(r, agent as Agent);
  } else if (variant === 2) {
    const same: (() => unknown)[] = [];
    if (d && typeof d.title === "string") same.push(() => (d.title = ` ${d.title}\n`));
    if (p.data_class !== "private") same.push(() => flip("data_class", "public"));
    if (p.ttl_s === undefined || p.ttl_s === 604800) same.push(() => flip("ttl_s", 604800));
    if (p.mime === undefined || p.mime === "text/markdown") same.push(() => flip("mime", "text/markdown"));
    if (typeof p.choice === "string" && (p.body === undefined || p.body === "")) same.push(() => flip("body", ""));
    if (c.method === "ask") same.push(() => ([c.method, p.kind] = ["send", "request"]));
    else if (p.kind === "request")
      same.push(() => {
        c.method = "ask";
        delete p.kind;
      });
    if (same.length) r.pick(same)();
  } else if (variant === 3) {
    const changes: (() => unknown)[] = [
      () => (p.data_class = p.data_class === "private" ? undefined : "private"),
      () => (p.ttl_s = p.ttl_s === 3600 ? 86400 : 3600),
      () => (p.mime = p.mime === "text/plain" ? "text/x-other" : "text/plain"),
    ];
    if (typeof p.choice === "string") {
      const options = target?.decision?.options.map((o) => o.id).filter((id) => id !== p.choice) ?? [];
      changes.push(() => (p.choice = options.length ? r.pick(options) : "x0"));
      changes.push(() => (p.choice = r.pick(["x0", optionId(r)])));
    }
    const siblings = m.asked.flatMap((a, i) => (target && a.asker === target.asker && i !== c.reply ? [i] : []));
    if (toHuman && siblings.length) changes.push(() => (c.reply = r.pick(siblings)));
    if (d) {
      changes.push(() => (d.type = d.type === "plan" ? "other" : "plan"));
      changes.push(() => (d.options[0].label = words(r)));
      changes.push(() => (d.context = words(r)));
      changes.push(() => (d.refs = [words(r)]));
      changes.push(() => (d.title = words(r)));
    } else if (typeof p.body === "string") changes.push(() => (p.body = words(r)));
    if (!isHuman(c.by) && toHuman && !("choice" in p)) {
      if (c.reply === undefined) changes.push(() => (p.thread = p.thread === `topic-${c.by}-0` ? `topic-${c.by}-1` : `topic-${c.by}-0`));
      if (c.method === "ask" || p.kind === "request") changes.push(() => flip("require_reply", true));
      // the kind: a message becomes a request and back
      if (!d)
        changes.push(() => {
          c.method = c.method === "ask" ? "send" : "ask";
          delete p.kind;
          delete p.require_reply;
        });
    }
    r.pick(changes)();
  }
  return c;
}

/** a command generator for one seed; it reads the model's state, never a broker's */
export function generator(seed: number) {
  const r = rng(seed);
  const keyed: Send[] = [];
  const keys: string[] = [];
  const key = () => (keys.length && r.chance(0.2) ? r.pick(keys) : keys[keys.push(`k${keys.length}`) - 1]!);
  const next = (m: Model): Cmd => {
    const roll = r.next();
    const requests = m.asked.flatMap((a, i) => (a.kind === "request" ? [i] : []));
    if (!m.asked.length || roll < 0.28) return ask(r, r.pick(AGENTS), m, key);
    if (roll < 0.34) return plain(r, r.pick(AGENTS), m, key);
    if (roll < 0.6) return reply(r, m, key);
    if (roll < 0.72) {
      const literal = r.pick(["msg_", "msg_zzzzzzzzz", UNKNOWN, `msg_zzzzzzzzz${"f".repeat(16)}`]);
      const after = r.chance(0.5) ? undefined : r.chance(0.6) ? r.int(0, m.asked.length - 1) : literal;
      const limit = r.chance(0.4) ? undefined : r.pick([1, 2, 3, 0, -1, 1.5, 2.9, 0.5, 100, 101, 1000]);
      return { op: "list", by: r.chance(0.8) ? r.pick(HUMANS) : r.pick(AGENTS), params: limit === undefined ? {} : { limit }, after };
    }
    if (roll < 0.8 && requests.length) {
      const ref = r.pick(requests);
      return { op: "wait", by: r.chance(0.8) ? m.asked[ref]!.asker : r.pick<Who>([...AGENTS, ...HUMANS]), ref };
    }
    if (keyed.length) return retry(r, r.pick(keyed), m);
    return ask(r, r.pick(AGENTS), m, key);
  };
  return (m: Model): Cmd => {
    const cmd = next(m);
    if (cmd.op === "send" && typeof cmd.params.client_id === "string") keyed.push(cmd);
    return cmd;
  };
}

/** commands, each answered with what the model expects of it */
export type Plan = Generator<Cmd, void, Expected>;

/** a command, then the human's delivery of the decision it stored, if it stored one */
function* thenInbox(m: Model, cmd: Cmd): Plan {
  const e = yield cmd;
  if ("sent" in e && e.fresh && e.asked?.decision) yield { op: "inbox", ref: m.asked.indexOf(e.asked) };
}

/** a listing as the human and as an agent, then a wait on every request */
function* finals(m: Model): Plan {
  yield { op: "list", by: "human", params: {} };
  yield { op: "list", by: "a", params: {} };
  for (const [ref, x] of m.asked.entries()) if (x.kind === "request") yield { op: "wait", by: x.asker, ref };
}

/** one seeded sequence of `steps` generated commands */
export function* sequence(m: Model, seed: number, steps: number): Plan {
  const next = generator(seed);
  for (let n = 0; n < steps; n++) yield* thenInbox(m, next(m));
  yield* finals(m);
}

/** what random draws do not reach: a full page of open decisions, and the rarest single faults */
export function* edges(m: Model): Plan {
  const pick = (title: string, more: D = {}): D => ({ title, options: [{ id: "go", label: "Go" }], ...more });
  for (let i = 0; i < 101; i++) yield { op: "send", by: AGENTS[i % 3]!, method: "send", params: { to: "local/", kind: "request", decision: pick(`q${i}`) } };
  yield { op: "list", by: "human", params: {} };
  yield { op: "list", by: "human2", params: { limit: 1000 } };
  yield { op: "list", by: "human", params: { limit: 100 }, after: 0 };
  yield* thenInbox(m, { op: "send", by: "a", method: "ask", params: { to: "local/", decision: pick("no refs", { refs: [] }) } });
  yield { op: "send", by: "b", method: "ask", params: { to: "local/", decision: pick("digit", { type: "1a" }) } };
  yield { op: "send", by: "c", method: "ask", params: { to: "local/", "\u0000": true, decision: pick("key") } };
  yield { op: "send", by: "a", method: "ask", params: { to: ["local/", "me/"], decision: pick("twice") } };
  yield { op: "send", by: "b", method: "ask", params: { to: "local/", decision: { title: "case", options: [{ id: "A1", label: "Upper" }] } } };
  yield { op: "send", by: "human", method: "send", reply: 0, params: { to: "local/a", kind: "reply", body: `use ${CREDENTIAL}` } };
  yield { op: "send", by: "c", method: "ask", params: { to: "local/", decision: { title: "long id", options: [{ id: "a".repeat(33), label: "Long" }] } } };
  yield { op: "send", by: "a", method: "ask", params: { to: "local/", decision: pick("token", { refs: [`ghp_${"a".repeat(36)}`] }) } };
  // whitespace by some definitions, removed in a multi-line member all the same
  yield* thenInbox(m, {
    op: "send",
    by: "b",
    method: "ask",
    params: { to: "local/", decision: pick("spaces", { context: "a\u000bb\u000cc\u0085d\ufeffe\u001cf" }) },
  });
  const request = m.asked.length;
  yield { op: "send", by: "b", method: "ask", params: { to: "local/", body: "a question" } };
  yield { op: "send", by: "human", method: "send", reply: request, params: { to: "local/b", kind: "reply", body: "first" } };
  yield { op: "send", by: "human2", method: "send", reply: request, params: { to: "local/b", kind: "reply", body: "second" } };
  yield { op: "wait", by: "b", ref: request };
  yield { op: "list", by: "human", params: { limit: 1 } };
  yield* keyed(m);
}

/** one retry per member of the section 7.7 key, changed alone or spelled at its default */
function* keyed(m: Model): Plan {
  const ask = (more: Params = {}, d: D = {}): Send => ({
    op: "send",
    by: "a",
    method: "ask",
    params: { to: "local/", client_id: "kd", decision: { title: "keyed", options: [{ id: "go", label: "Go" }], ...d }, ...more },
  });
  const asked = m.asked.length;
  yield* thenInbox(m, ask());
  const same = [{ to: ["local/"] }, { data_class: "public" }, { ttl_s: 604800 }, { mime: "text/markdown" }];
  for (const more of same) yield ask(more);
  yield { ...ask({ kind: "request" }), method: "send" };
  yield ask({}, { title: " keyed\n" });
  for (const more of [{ data_class: "private" }, { ttl_s: 3600 }, { mime: "text/plain" }, { require_reply: true }, { thread: "topic-a-9" }]) yield ask(more);
  yield ask({}, { type: "plan" });
  yield ask({}, { options: [{ id: "go", label: "Went" }] });
  yield { ...ask(), reply: 0 };
  const plain: Send = { op: "send", by: "b", method: "send", params: { to: "local/", body: "plain", client_id: "kp" } };
  const message = m.asked.length;
  yield plain;
  yield { ...plain, method: "ask" };
  yield { ...plain, params: { ...plain.params, body: "other" } };
  const two = m.asked.length;
  yield {
    op: "send",
    by: "c",
    method: "ask",
    params: {
      to: "local/",
      decision: {
        title: "two",
        options: [
          { id: "go", label: "Go" },
          { id: "stop", label: "Stop" },
        ],
      },
    },
  };
  const answer = (more: Params = {}): Send => ({
    op: "send",
    by: "human",
    method: "send",
    reply: two,
    params: { to: "local/c", kind: "reply", choice: "go", client_id: "ka", ...more },
  });
  yield answer();
  yield answer();
  yield answer({ body: "" });
  yield answer({ choice: "stop" });
  yield answer({ body: "a note" });
  yield { ...answer(), reply: 2 };
  const toB: Send = { op: "send", by: "human2", method: "send", reply: message, params: { to: "local/b", kind: "reply", body: "seen", client_id: "kr" } };
  yield toB;
  yield { ...toB, params: { ...toB.params, to: "local/c" } };
  yield { op: "wait", by: "a", ref: asked };
}
