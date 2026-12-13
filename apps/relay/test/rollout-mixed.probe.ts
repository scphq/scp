import { Database } from "bun:sqlite";
import { Miniflare } from "miniflare";
import { strict as assert } from "node:assert";
import { existsSync, readdirSync } from "node:fs";
import { join } from "node:path";
import type { Readable } from "node:stream";
import { migrateDirectory, script } from "./harness";
import { type Answer, reviewObject, reviewPolicy, seedReviewMembers } from "./review-fixture";

const [oldRoot, store, head, base, mode] = process.argv.slice(2);
if (!oldRoot || !store || !head || !base || !["fenced", "unfenced"].includes(mode ?? "")) throw new Error("Run scripts/probe-rollout-mixed.sh");
const bundles = { new: await script(), old: await script(join(oldRoot, "apps/relay/test/worker/rollout-entry.ts")) };
const durableObjectsPersist = join(store, "objects");
const d1Persist = join(store, "directory");
let objectId: string | undefined;
let initialized = false;

function snapshot() {
  if (!objectId || !existsSync(durableObjectsPersist)) return null;
  const files = readdirSync(durableObjectsPersist, { recursive: true, encoding: "utf8" }).filter((f) => f.endsWith(`${objectId}.sqlite`));
  assert.equal(files.length, 1, "expected one stopped SQLite file for the named Durable Object");
  const db = new Database(join(durableObjectsPersist, files[0]!), { readonly: true });
  try {
    const rows = (table: string) => db.query<Record<string, unknown>, []>(`SELECT * FROM obj_${table} ORDER BY id`).all();
    return { items: rows("items"), spaces: rows("spaces"), reviews: rows("reviews"), events: rows("events") };
  } finally {
    db.close();
  }
}

async function step(bundle: keyof typeof bundles, call: string, method: string, params: Record<string, unknown>, expected: string | null = null, actor = "m") {
  const before = snapshot();
  const mf = new Miniflare({
    modules: true,
    script: bundles[bundle],
    compatibilityDate: "2026-06-01",
    compatibilityFlags: ["nodejs_compat", "global_fetch_strictly_public"],
    durableObjects: { HUB: { className: "OrgHub", useSQLite: true } },
    durableObjectsPersist,
    d1Persist,
    d1Databases: { DB: "rollout" },
    kvNamespaces: ["OAUTH_KV"],
    bindings: { RELAY_ORIGIN: "https://relay.test", SESSION_SECRET: "rollout-test", MAILER: "log" },
    handleRuntimeStdio(stdout: Readable, stderr: Readable) {
      stdout.pipe(process.stderr, { end: false });
      stderr.pipe(process.stderr, { end: false });
    },
  });
  let answer: Answer;
  try {
    if (!initialized) {
      await migrateDirectory(mf);
      await seedReviewMembers(mf);
      initialized = true;
    }
    const { id, hub, rpc } = await reviewObject(mf);
    objectId ??= id;
    assert.equal(id, objectId);
    answer = method === "raw" ? ((await (await hub.fetch("https://hub.internal/test/drop-review")).json()) as Answer) : await rpc(method, params, actor);
  } finally {
    await mf.dispose();
  }
  const after = snapshot();
  const error = answer.error?.data.code ?? null;
  console.log(JSON.stringify({ bundle, head, base, mode, objectId, call, method, params, actor, error, message: answer.error?.message, before, after }));
  assert(after);
  if (error || method === "obj_get" || method === "obj_reviews") assert.deepEqual(after, before, call);
  assert.equal(error, expected, call);
  if (!expected) assert(answer.result, call);
  if (method === "raw") assert.match(answer.error!.message, /review required/);
  if (method === "obj_update" && !error) assert.equal(answer.result!.state, "done", call);
  return answer.result!;
}

await step("new", "create P", "obj_space_create", { slug: "p", key: "P", access: "org_write", settings: { review: reviewPolicy } });
await step("new", "create Q", "obj_space_create", { slug: "q", key: "Q" });
for (const [space, title] of [
  ["p", "X"],
  ["p", "Y"],
  ["q", "first"],
  ["q", "second"],
])
  await step("new", `create ${title}`, "obj_create", { space, title, kind: "issue" });
const item = "P-2";
const pin = await step("new", "pin Y", "obj_reviews", { item });
const { review } = await step("new", "request Y", "obj_review_request", {
  item,
  reviewer: "mb_n",
  if_material: pin.material,
  if_version: pin.version,
  if_review: pin.latest_id,
});
await step("new", "approve Y", "obj_review_decide", { item, review: review.id, decision: "approved" }, null, "n");
const done = { state: "done" };
async function downgrade(pass: number) {
  await step("old", "close X", "obj_update", { item: "P-1", set: done }, "unavailable");
  await step("old", "create completed", "obj_create", { space: "p", title: "legacy", kind: "issue", ...done }, "unavailable");
  await step(
    "old",
    "drop policy via RPC",
    "obj_space_update",
    { space: "p", set: { settings: { review: null } } },
    mode === "fenced" ? "unavailable" : "invalid_params",
  );
  await step("old", "replace stored settings", "raw", {}, "sqlite_abort");
  await step("old", "close Q", "obj_update", { item: `Q-${pass}`, set: done }, mode === "fenced" ? "unavailable" : null);
  const x = await step("old", "read X", "obj_get", { item: "P-1" });
  assert.notEqual(x.state, "done");
  const y = await step("old", "read Y", "obj_get", { item });
  assert.equal(y.state === "done", pass === 2);
}
await downgrade(1);
await step("new", "close Y", "obj_update", { item, set: done });
const used = snapshot()!;
assert.equal(used.reviews[0]!.used_version, used.items.find((row) => row.title === "Y")!.version);
await downgrade(2);
