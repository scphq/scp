/**
 * Objectives at scale on one broker: loads a space with N issues under a project tree (obj_batch, 100 per call), then times pages of
 * obj_items over indexed filters and sorts, search, a deep obj_update and obj_get with its rollup.
 *
 *   bun packages/conformance/src/bench/obj-scale.ts --target ts --issues 50000
 *   SCP_BROKER_BIN=crates/target/release/scp-broker bun packages/conformance/src/bench/obj-scale.ts --target rust
 */
import { parseArgs } from "node:util";
import { BrokerTarget, type brokerTargetNames } from "../broker/target";
import { RelayClient } from "../../../broker/src/client";

const { values: opts } = parseArgs({
  options: {
    target: { type: "string", default: "ts" },
    issues: { type: "string", default: "50000" },
    rounds: { type: "string", default: "40" },
  },
});
const issues = Number(opts.issues);
const rounds = Number(opts.rounds);
const pct = (values: number[], p: number) => {
  const sorted = [...values].sort((a, b) => a - b);
  return Math.round((sorted[Math.min(sorted.length - 1, Math.floor((sorted.length * p) / 100))] ?? 0) * 10) / 10;
};
const spread = (values: number[]) => ({ p50: pct(values, 50), p95: pct(values, 95), max: pct(values, 100) });

const target = new BrokerTarget(opts.target as (typeof brokerTargetNames)[number]);
await target.start();
try {
  const human = await RelayClient.connect(target.socket);
  await human.hello({ human: true, tty: true });
  const call = <T = Record<string, unknown>>(method: string, params: Record<string, unknown>) => human.request(method, params) as Promise<T>;
  await call("obj_space_create", { slug: "big", key: "BIG" });
  for (const name of ["bug", "perf", "docs"]) await call("obj_put", { type: "label", space: "big", name });
  const top = await call<{ id: string }>("obj_create", { space: "big", kind: "project", title: "top" });
  const projects: string[] = [];
  let parent = top.id;
  for (let d = 0; d < 8; d++) {
    const p = await call<{ id: string }>("obj_create", { parent, kind: "project", title: `level ${d}` });
    projects.push(p.id);
    parent = p.id;
  }
  const states = ["backlog", "todo", "in_progress", "in_review", "done", "canceled"];
  const words = ["rate", "limit", "publish", "bridge", "hub", "cursor", "index", "search", "rollup", "cycle", "agent", "owner"];
  const loadStart = performance.now();
  for (let n = 0; n < issues; n += 100) {
    const ops = [];
    for (let k = n; k < Math.min(issues, n + 100); k++)
      ops.push({
        method: "obj_create",
        params: {
          parent: projects[k % projects.length],
          kind: "issue",
          title: `${words[k % words.length]} ${words[(k * 7) % words.length]} task ${k}`,
          body: `body of ${k} ${words[(k * 3) % words.length]}`,
          priority: k % 5,
          state: states[k % states.length],
          estimate: (k % 4) + 1,
          labels: k % 3 === 0 ? ["bug"] : k % 5 === 0 ? ["perf"] : [],
          subscribe: false,
        },
      });
    await call("obj_batch", { ops });
  }
  const loadS = Math.round((performance.now() - loadStart) / 100) / 10;
  const time = async (params: Record<string, unknown>) => {
    const out: number[] = [];
    let cursor: string | null = null;
    for (let r = 0; r < rounds; r++) {
      const t = performance.now();
      const page: { cursor: string | null } = await call("obj_items", { space: "big", limit: 50, ...params, ...(cursor && r % 4 ? { cursor } : {}) });
      out.push(performance.now() - t);
      cursor = page.cursor;
    }
    return spread(out);
  };
  const results: Record<string, unknown> = { target: opts.target, issues, load_s: loadS };
  results.list_default = await time({});
  results.state_in = await time({ filter: "state:todo,in_progress" });
  results.label = await time({ filter: "label:bug" });
  results.priority_sort = await time({ filter: "priority:<=high", sort: [{ field: "priority", dir: "asc" }] });
  results.under_project = await time({ filter: { field: "project", op: "under", value: projects[4] } });
  results.due_sort = await time({ sort: [{ field: "due", dir: "asc" }] });
  results.search = await time({ q: "rate lim" });
  results.decisions = await time({ view: "decisions" });
  const leaf = (await call<{ items: { id: string }[] }>("obj_items", { space: "big", filter: { field: "parent", op: "eq", value: projects[7] }, limit: 1 }))
    .items[0]!;
  const upd: number[] = [];
  const get: number[] = [];
  for (let r = 0; r < rounds; r++) {
    let t = performance.now();
    await call("obj_update", { item: leaf.id, set: { state: states[r % states.length], estimate: (r % 3) + 1 } });
    upd.push(performance.now() - t);
    t = performance.now();
    await call("obj_get", { item: top.id });
    get.push(performance.now() - t);
  }
  results.update_depth9 = spread(upd);
  results.get_rollup = spread(get);
  console.log(JSON.stringify(results, null, 2));
  human.close();
} finally {
  await target.stop();
}
