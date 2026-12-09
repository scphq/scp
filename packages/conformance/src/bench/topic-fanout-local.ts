/**
 * Local topic fan-out bench: one broker, a topic with N connected subscribers, then publishes from one and from several publishers, while
 * another connection calls whoami all the time. Its slowest call bounds how long a publish keeps the broker from answering others.
 * With --readers every subscriber waits in inbox and acks what it gets.
 *
 *   SCP_BROKER_BIN=crates/target/release/scp-broker bun packages/conformance/src/bench/topic-fanout-local.ts --target rust --subscribers 1000
 */
import { parseArgs } from "node:util";
import { BrokerTarget, type brokerTargetNames } from "../broker/target";
import { BrokerWire } from "../broker/wire";

const { values: opts } = parseArgs({
  options: {
    target: { type: "string", default: "ts" },
    subscribers: { type: "string", default: "1000" },
    publishers: { type: "string", default: "1,4" },
    rounds: { type: "string", default: "40" },
    readers: { type: "boolean", default: false },
  },
});
const subscribers = Number(opts.subscribers);
const rounds = Number(opts.rounds);
const pct = (values: number[], p: number) => {
  const sorted = [...values].sort((a, b) => a - b);
  return Math.round((sorted[Math.min(sorted.length - 1, Math.floor((sorted.length * p) / 100))] ?? 0) * 10) / 10;
};
const spread = (values: number[]) => ({ p50: pct(values, 50), p95: pct(values, 95), max: pct(values, 100) });

const target = new BrokerTarget(opts.target as (typeof brokerTargetNames)[number], { limits: { topicSubscribers: Math.max(1000, subscribers) } });
await target.start();
const wires: BrokerWire[] = [];
const agent = async (handle: string) => {
  const wire = await BrokerWire.connect(target.socket);
  wires.push(wire);
  await wire.hello({ claim: { handle, harness: "codex" } });
  return wire;
};
let open = true;
try {
  const topic = "local/#bench";
  const lanes = opts.publishers!.split(",").map(Number);
  const publishers = await Promise.all(Array.from({ length: Math.max(...lanes) }, (_, i) => agent(`p${i}`)));
  await publishers[0]!.request("topic_create", { topic, open: "all", subscribe: false });
  let received = 0;
  for (let i = 0; i < subscribers; i += 25)
    await Promise.all(
      Array.from({ length: Math.min(25, subscribers - i) }, async (_, k) => {
        const wire = await agent(`s${i + k}`);
        await wire.request("subscribe", { topic });
        if (!opts.readers) return;
        void (async () => {
          while (open) {
            const { messages } = await wire.request<{ messages: { seq: number }[] }>("inbox", { wait_s: 20 });
            received += messages.length;
            if (messages.length) await wire.request("ack", { seqs: messages.map((m) => m.seq) });
          }
        })().catch(() => {});
      }),
    );
  const probe = await agent("probe");
  for (const lane of lanes) {
    const published: number[] = [];
    const probed: number[] = [];
    let reached = 0;
    let running = true;
    const before = received;
    const probing = (async () => {
      while (running) {
        const at = performance.now();
        await probe.request("whoami");
        probed.push(performance.now() - at);
        await Bun.sleep(1);
      }
    })();
    const began = performance.now();
    await Promise.all(
      publishers.slice(0, lane).map(async (wire, p) => {
        for (let r = 0; r < rounds / lane; r++) {
          const at = performance.now();
          const sent = await wire.request<{ reached: number }>("publish", { topic, body: `news ${lane} ${p} ${r}` });
          published.push(performance.now() - at);
          reached += sent.reached;
        }
      }),
    );
    const wall = performance.now() - began;
    while (opts.readers && received - before < reached && performance.now() - began < 60_000) await Bun.sleep(5);
    const landed = performance.now() - began;
    running = false;
    await probing;
    console.log(
      JSON.stringify({
        target: opts.target,
        subscribers,
        publishers: lane,
        publishes: published.length,
        reached,
        publish_ms: spread(published),
        whoami_ms: spread(probed),
        wall_ms: Math.round(wall),
        ...(opts.readers ? { all_read_ms: Math.round(landed), read: received - before } : {}),
      }),
    );
  }
} finally {
  open = false;
  for (const wire of wires) void wire.close();
  await target.dispose();
}
process.exit(0);
