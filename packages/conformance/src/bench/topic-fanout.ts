/**
 * Topic fan-out bench: one hub target, a topic with N subscribers spread over five bridges, then sequential publishes and publishes
 * from concurrent publishers. With --contacts the subscribers belong to a contact account. Reports publish latency, the time until every bridge has every delivery, and refused publishes.
 *
 *   SCP_RELAY_BIN=crates/target/release/scp-relay bun packages/conformance/src/bench/topic-fanout.ts --target rust-sqlite
 *   SCP_CONFORMANCE_PG=postgres://... bun packages/conformance/src/bench/topic-fanout.ts --target rust-pg --subscribers 1000
 */
import { parseArgs } from "node:util";
import { ProcessTarget } from "../targets";
import { Wire } from "../wire";

const { values: opts } = parseArgs({
  options: {
    target: { type: "string", default: "ts" },
    subscribers: { type: "string", default: "1000" },
    publishes: { type: "string", default: "10" },
    publishers: { type: "string", default: "4" },
    rounds: { type: "string", default: "10" },
    contacts: { type: "boolean", default: false },
  },
});
const subscribers = Number(opts.subscribers);
const machines = 5;
const per = Math.ceil(subscribers / machines);

const view = (handle: string) => ({
  address: `me/${handle}`,
  kind: "agent",
  harness: "cli",
  model: null,
  cwd: null,
  labels: {},
  status: null,
  presence: "online",
  last_seen: new Date().toISOString(),
  title: null,
  wake: null,
  tree: handle,
  parent_ep: null,
  parent_addr: null,
  depth: 0,
  rules: null,
  caps: null,
  incarnation: `${handle}.1`,
});

const pct = (values: number[], p: number) => {
  const sorted = [...values].sort((a, b) => a - b);
  return sorted.length ? Math.round(sorted[Math.min(sorted.length - 1, Math.floor((sorted.length * p) / 100))]!) : 0;
};

const target = new ProcessTarget(opts.target!);
await target.start({ topicSubscribers: Math.max(1000, subscribers) });
try {
  const account = `bench-${crypto.randomUUID().slice(0, 8)}`;
  const { token } = await target.mint(account, "member", { device: true });
  const reader = opts.contacts ? `${account}-peer` : account;
  const readerToken = opts.contacts ? (await target.mint(reader, "member", { device: true })).token : token;
  if (opts.contacts) {
    await target.contact("invite", account, reader);
    await target.contact("accept", reader, account);
  }
  const bridge = async (machine: string, handles: string[], as = token) => {
    const wire = await Wire.connect(target.url, as);
    await wire.hello({ machine, bridge: true, topics: true });
    for (let i = 0; i < handles.length; i += 500) await wire.result("mirror", { endpoints: handles.slice(i, i + 500).map(view), full: false });
    await wire.result("subscribe", { after: 0 });
    return wire;
  };
  const writers = Number(opts.publishers);
  const pub = await bridge(
    "pub",
    Array.from({ length: writers }, (_, i) => `p${i}`),
  );
  const call = (wire: Wire, from: string, method: string, params: object) => wire.call("topic_forward", { from, method, params }, 60_000);
  const topic = `${account}/#bench`;
  await call(pub, "p0", "topic_create", { topic, open: opts.contacts ? "all" : "org", subscribe: false });
  const bridges: Wire[] = [];
  for (let m = 0; m < machines; m++) {
    const handles = Array.from({ length: per }, (_, i) => `s${m}x${i}`);
    const wire = await bridge(`sub${m}`, handles, readerToken);
    for (let i = 0; i < handles.length; i += 50) await Promise.all(handles.slice(i, i + 50).map((h) => call(wire, h, "subscribe", { topic })));
    bridges.push(wire);
  }
  const delivered = (id: string) =>
    bridges.reduce((n, b) => n + b.frames.filter((f) => f.method === "deliver" && (f.params as { message: { id: string } }).message.id === id).length, 0);
  const until = async (id: string, started: number) => {
    const deadline = Date.now() + 60_000;
    while (delivered(id) < per * machines && Date.now() < deadline) await Bun.sleep(5);
    return { all: delivered(id) === per * machines, ms: performance.now() - started };
  };

  const sequential: number[] = [];
  const landed: number[] = [];
  let missing = 0;
  for (let i = 0; i < Number(opts.publishes); i++) {
    const started = performance.now();
    const frame = await call(pub, "p0", "publish", { topic, body: `sequential ${i}` });
    sequential.push(performance.now() - started);
    const result = frame.result as { id: string; reached: number; queued: number };
    const done = await until(result.id, started);
    landed.push(done.ms);
    if (!done.all) missing++;
  }

  const concurrent: number[] = [];
  let refused = 0;
  let retried = 0;
  const startedAll = performance.now();
  await Promise.all(
    Array.from({ length: writers }, async (_, w) => {
      for (let r = 0; r < Number(opts.rounds); r++) {
        for (let attempt = 0; ; attempt++) {
          const started = performance.now();
          const frame = await call(pub, `p${w}`, "publish", { topic, body: `concurrent ${w} ${r}` });
          if (!frame.error) {
            concurrent.push(performance.now() - started);
            break;
          }
          if (frame.error.data.code !== "unavailable" || attempt >= 5) {
            refused++;
            break;
          }
          retried++;
        }
      }
    }),
  );
  const wall = performance.now() - startedAll;
  const report = {
    target: opts.target,
    contacts: opts.contacts,
    subscribers: per * machines,
    publish_ms: { p50: pct(sequential, 50), p95: pct(sequential, 95) },
    all_delivered_ms: { p50: pct(landed, 50), p95: pct(landed, 95) },
    publishes_missing_deliveries: missing,
    concurrent: {
      publishers: writers,
      publishes: writers * Number(opts.rounds),
      publish_ms: { p50: pct(concurrent, 50), p95: pct(concurrent, 95) },
      retried,
      refused,
      wall_ms: Math.round(wall),
    },
  };
  console.log(JSON.stringify(report));
  for (const wire of [pub, ...bridges]) await wire.close();
} finally {
  await target.stop();
}
