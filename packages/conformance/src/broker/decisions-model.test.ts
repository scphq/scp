import { AGENTS, type Cmd, type Expected, Model, bodyOf, generator, type Who } from "./decisions-model";
import { type BrokerFixture, brokerSuite, test } from "./suite";
import { type BrokerWire, WireError } from "./wire";

const SEED = 7140;
const SEQUENCES = 12;
// about 28 s per broker locally: the suite's wire polls for each response every 20 ms
const STEPS = 80;
const ID = /^msg_[0-9a-z]{9}[0-9a-f]{16}$/;

type Result = Record<string, any>;
type Actual = { ok: Result } | { code: string | undefined; message: string };

async function run(wires: Record<Who, BrokerWire>, m: Model, cmd: Cmd): Promise<Actual> {
  const wire = wires[cmd.by];
  try {
    if (cmd.op === "list") return { ok: await wire.request("decisions", { ...cmd.params, ...(cmd.after !== undefined && { after: m.id(cmd.after) }) }) };
    if (cmd.op === "wait") return { ok: await wire.request("ask_wait", { id: m.id(cmd.ref), wait_s: 0 }) };
    const params = { ...cmd.params, ...(cmd.reply !== undefined && { reply_to: m.id(cmd.reply) }), ...(cmd.method === "ask" && { wait_s: 0 }) };
    return { ok: await wire.request(cmd.method, params, { unchecked: true }) };
  } catch (error) {
    if (error instanceof WireError) return { code: error.code, message: error.frame.error!.message };
    throw error;
  }
}

/** both sides in one comparable shape: only the fields SPEC 7.14 and the sections it names define */
function views(e: Expected, a: Actual, seen: Set<string>): [unknown, unknown] {
  if ("error" in e) return [e, "ok" in a ? { ok: a.ok } : { error: a.code, message: e.message && a.message }];
  if (!("ok" in a)) return [e, { error: a.code, message: a.message }];
  const r = a.ok;
  if ("sent" in e) {
    const pending = e.fresh && e.ask ? r.pending : undefined;
    const expected = e.fresh ? { id: "new", pending: e.ask || undefined } : { id: e.sent.id, duplicate: true };
    return [expected, { id: ID.test(r.id) && !seen.has(r.id) ? "new" : r.id, duplicate: r.duplicate, pending }];
  }
  if ("list" in e) {
    const listed = e.list.map((x) => ({
      id: x.id,
      thread: x.thread,
      kind: "request",
      from: `local/${x.asker}`,
      body: bodyOf(x.decision!),
      data_class: x.private ? "private" : "public",
      decision: x.decision,
    }));
    const actual = (r.decisions as Result[]).map((x) => ({
      id: x.id,
      thread: x.thread,
      kind: x.kind,
      from: x.from?.address,
      body: x.body?.text,
      data_class: x.data_class,
      decision: x.decision,
      seq: x.seq,
      choice: x.choice,
    }));
    return [
      { decisions: listed, next: e.next },
      { decisions: actual, next: r.next },
    ];
  }
  const reply = e.wait && { id: e.wait.reply.id, kind: "reply", choice: e.wait.choice, body: e.wait.text };
  return [
    reply ? { reply } : { pending: true },
    r.reply ? { reply: { id: r.reply.id, kind: r.reply.kind, choice: r.reply.choice, body: r.reply.body?.text } } : { pending: r.pending },
  ];
}

const short = (_: string, v: unknown) => (typeof v === "string" && v.length > 60 ? `${v.slice(0, 40)}...(${v.length} units)` : v);
const show = (v: unknown) => JSON.stringify(v, short);

/** one seeded sequence on a fresh broker; a mismatch report, or undefined when every response agrees with the model */
async function sequence(broker: BrokerFixture, seed: number): Promise<string | undefined> {
  const wires: Partial<Record<Who, BrokerWire>> = { human: await broker.human(), human2: await broker.human() };
  for (const agent of AGENTS) wires[agent] = await broker.agent(agent);
  const all = wires as Record<Who, BrokerWire>;
  const m = new Model();
  const next = generator(seed);
  const log: string[] = [];
  const seen = new Set<string>();
  const step = async (cmd: Cmd) => {
    const expected = m.step(cmd);
    const actual = await run(all, m, cmd);
    const resolved = cmd.op === "send" ? { ...cmd, reply: cmd.reply === undefined ? undefined : m.id(cmd.reply) } : cmd;
    log.push(`${log.length + 1}. ${show(resolved)}`);
    const [want, got] = views(expected, actual, seen);
    if (show(want) !== show(got)) return `seed ${seed}, the shortest failing prefix:\n${log.join("\n")}\nmodel:  ${show(want)}\nbroker: ${show(got)}`;
    if ("sent" in expected && expected.fresh && "ok" in actual) {
      Object.assign(expected.sent, { id: actual.ok.id, thread: actual.ok.thread });
      seen.add(actual.ok.id);
    }
  };
  for (let n = 0; n < STEPS; n++) {
    const failed = await step(next(m));
    if (failed) return failed;
  }
  const finals: Cmd[] = [
    { op: "list", by: "human", params: {} },
    { op: "list", by: "a", params: {} },
    ...m.asked.flatMap((x, ref): Cmd[] => (x.decision ? [{ op: "wait", by: x.asker, ref }] : [])),
  ];
  for (const cmd of finals) {
    const failed = await step(cmd);
    if (failed) return failed;
  }
}

brokerSuite("broker decisions model", (start) => {
  test(`${SEQUENCES} seeded sequences of ${STEPS} commands agree with the reference model of section 7.14`, async () => {
    const failures: string[] = [];
    for (let i = 0; i < SEQUENCES; i++) {
      const broker = await start();
      const failed = await sequence(broker, SEED + i);
      if (failed) failures.push(failed);
      await broker.closeWires();
      await broker.target.dispose();
    }
    if (failures.length) throw new Error(failures.join("\n\n"));
  }, 120_000);
});
