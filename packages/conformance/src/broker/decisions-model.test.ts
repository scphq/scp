import { AGENTS, type Cmd, type Expected, Model, NEW_ID, NEW_THREAD, type Plan, edges, sequence, want, type Who } from "./decisions-model";
import { type BrokerFixture, brokerSuite, test } from "./suite";
import { type BrokerWire, WireError } from "./wire";

const SEED = 7140;
const SEQUENCES = 12;
// the suite's wire polls for each response every 20 ms, which bounds the commands per run
const STEPS = 80;
const ID = /^msg_[0-9a-z]{9}[0-9a-f]{16}$/;
const THREAD = /^thr_/;

type Result = Record<string, any>;
type Actual = { ok: Result } | { code: string | undefined; rpc: number | undefined; message: string };
type Seen = { ids: Set<string>; threads: Set<string> };

async function run(wires: Record<Who, BrokerWire>, m: Model, cmd: Cmd): Promise<Actual> {
  try {
    if (cmd.op === "inbox") return { ok: await wires.human.request("inbox", { after: m.asked[cmd.ref]!.seq! - 1, limit: 1 }) };
    const wire = wires[cmd.by];
    if (cmd.op === "list") return { ok: await wire.request("decisions", { ...cmd.params, ...(cmd.after !== undefined && { after: m.id(cmd.after) }) }) };
    if (cmd.op === "wait") return { ok: await wire.request("ask_wait", { id: m.id(cmd.ref), wait_s: 0 }) };
    const params = { ...cmd.params, ...(cmd.reply !== undefined && { reply_to: m.id(cmd.reply) }), ...(cmd.method === "ask" && { wait_s: 0 }) };
    return { ok: await wire.request(cmd.method, params, { unchecked: true }) };
  } catch (error) {
    if (error instanceof WireError) return { code: error.code, rpc: error.rpcCode, message: error.frame.error!.message };
    throw error;
  }
}

const envelopeOf = (x: Result) => ({
  id: x.id,
  thread: x.thread,
  reply_to: x.reply_to,
  kind: x.kind,
  from: x.from?.address,
  to: x.to,
  body: { text: x.body?.text, mime: x.body?.mime },
  data_class: x.data_class,
  ttl: (Date.parse(x.expires_at) - Date.parse(x.created_at)) / 1000,
  require_reply: x.require_reply,
  decision: x.decision,
  choice: x.choice,
  seq: x.seq,
});
const replyOf = (x: Result) => ({
  id: x.id,
  thread: x.thread,
  reply_to: x.reply_to,
  kind: x.kind,
  from: x.from?.address,
  to: x.to,
  choice: x.choice,
  body: x.body?.text,
});
const stored = (deliveries: Result[] | undefined) => deliveries?.map(({ endpoint, address, seq }) => ({ endpoint, address, seq }));

/** the broker's answer in the shape of {@link want}, read only from the fields sections 7.2, 7.3, 7.12 and 7.14 define */
function got(e: Expected, a: Actual, seen: Seen): unknown {
  if (!("ok" in a)) return { error: a.code, rpc: a.rpc, message: "error" in e && e.message ? a.message : undefined };
  const r = a.ok;
  if ("error" in e) return { ok: r };
  if ("sent" in e) {
    const wait = { pending: r.pending || undefined, expired: r.expired, reply: r.reply && replyOf(r.reply) };
    if (!e.fresh) return { id: r.id, thread: r.thread, deliveries: stored(r.deliveries), duplicate: r.duplicate || undefined, ...wait };
    const id = ID.test(r.id) && !seen.ids.has(r.id) ? NEW_ID : r.id;
    const thread = THREAD.test(r.thread) && !seen.threads.has(r.thread) ? NEW_THREAD : r.thread;
    return { id, thread, deliveries: r.deliveries?.map((d: Result) => d.address), duplicate: r.duplicate || undefined, ...wait };
  }
  if ("list" in e) return { decisions: (r.decisions as Result[]).map(envelopeOf), next: r.next };
  if ("inbox" in e) return { messages: (r.messages as Result[]).map(envelopeOf) };
  return r.reply ? { reply: replyOf(r.reply) } : { pending: r.pending, expired: r.expired };
}

const short = (_: string, v: unknown) => (typeof v === "string" && v.length > 60 ? `${v.slice(0, 40)}...(${v.length} units)` : v);
const show = (v: unknown) => JSON.stringify(v, short);
const named = (m: Model, cmd: Cmd) =>
  cmd.op === "send" ? { ...cmd, reply: cmd.reply === undefined ? undefined : m.id(cmd.reply) } : cmd.op === "list" ? cmd : { ...cmd, id: m.id(cmd.ref) };

function report(label: string, log: string[], model: string, broker: string) {
  let at = 0;
  while (model[at] === broker[at]) at++;
  const around = (s: string) => s.slice(Math.max(0, at - 100), at + 100);
  return `${label}, the shortest failing prefix:\n${log.join("\n")}\nfirst difference at character ${at}:\n  model:  ${around(model)}\n  broker: ${around(broker)}\nmodel:  ${show(JSON.parse(model))}\nbroker: ${show(JSON.parse(broker))}`;
}

/** one plan on a fresh broker; a mismatch report, or undefined when every answer agrees with the model */
async function play(broker: BrokerFixture, label: string, plan: (m: Model) => Plan): Promise<string | undefined> {
  const wires: Partial<Record<Who, BrokerWire>> = { human: await broker.human(), human2: await broker.human() };
  for (const agent of AGENTS) wires[agent] = await broker.agent(agent);
  const m = new Model();
  const steps = plan(m);
  const log: string[] = [];
  const seen: Seen = { ids: new Set(), threads: new Set() };
  for (let next = steps.next(); !next.done; ) {
    const cmd = next.value;
    const expected = m.step(cmd);
    const actual = await run(wires as Record<Who, BrokerWire>, m, cmd);
    log.push(`${log.length + 1}. ${show(named(m, cmd))}`);
    const [model, answer] = [JSON.stringify(want(expected)), JSON.stringify(got(expected, actual, seen))];
    if (model !== answer) return report(label, log, model, answer);
    if ("sent" in expected && expected.fresh && "ok" in actual) {
      const r = actual.ok;
      Object.assign(expected.sent, { id: r.id, thread: r.thread, deliveries: stored(r.deliveries) });
      if (expected.asked) expected.asked.seq = r.deliveries[0].seq;
      seen.ids.add(r.id);
      seen.threads.add(r.thread);
    }
    next = steps.next(expected);
  }
}

brokerSuite("broker decisions model", (start) => {
  test(`${SEQUENCES} seeded sequences of ${STEPS} commands and the edge cases agree with the reference model of section 7.14`, async () => {
    const plans: [string, (m: Model) => Plan][] = Array.from({ length: SEQUENCES }, (_, i) => [`seed ${SEED + i}`, (m: Model) => sequence(m, SEED + i, STEPS)]);
    plans.push(["the edge cases", edges]);
    const failures: string[] = [];
    for (const [label, plan] of plans) {
      const broker = await start();
      const failed = await play(broker, label, plan);
      if (failed) failures.push(failed);
      await broker.closeWires();
      await broker.target.dispose();
    }
    if (failures.length) throw new Error(failures.join("\n\n"));
  }, 120_000);
});
