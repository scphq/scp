import { Database } from "bun:sqlite";
import { LIMITS, PROTOCOL, RelayCore, sha256Hex, type SqlValue } from "@scp-dev/core";
import { Miniflare, type WebSocket } from "miniflare";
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
    const marked = !!db.query("SELECT 1 FROM obj_review_policy WHERE space = ''").get();
    const receipts = db.query<{ op_id: string }, []>("SELECT op_id FROM obj_grant_receipts ORDER BY op_id").all();
    return { items: rows("items"), spaces: rows("spaces"), reviews: rows("reviews"), events: rows("events"), marked, receipts };
  } finally {
    db.close();
  }
}

type ReviewObject = Awaited<ReturnType<typeof reviewObject>>;

async function withBundle<T>(bundle: keyof typeof bundles, invoke: (object: ReviewObject) => Promise<T>, source = bundles[bundle]) {
  const mf = new Miniflare({
    modules: true,
    script: source,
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
  try {
    if (!initialized) {
      await migrateDirectory(mf);
      await seedReviewMembers(mf);
      initialized = true;
    }
    const object = await reviewObject(mf);
    objectId ??= object.id;
    assert.equal(object.id, objectId);
    return await invoke(object);
  } finally {
    await mf.dispose();
  }
}

async function step(bundle: keyof typeof bundles, call: string, method: string, params: Record<string, unknown>, expected: string | null = null, actor = "m") {
  const before = snapshot();
  const answer = await withBundle(bundle, async ({ hub, rpc }) =>
    method === "raw" ? ((await (await hub.fetch("https://hub.internal/test/drop-review")).json()) as Answer) : rpc(method, params, actor),
  );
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

async function openBridge(hub: ReviewObject["hub"], expiresAt: number) {
  const login = { tokenId: "dev_m", userId: "org", actorId: "m", role: "owner", scoped: false, expiresAt };
  const response = await hub.fetch("https://hub.internal/ws", {
    headers: { upgrade: "websocket", "x-scp-hub-org": "reviewco", "x-scp-hub-grant": JSON.stringify(login) },
  });
  const ws = response.webSocket;
  assert(ws);
  ws.accept();
  return ws;
}

function bridgeRpc(ws: WebSocket) {
  let id = 0;
  return <T>(method: string, params: Record<string, unknown>) =>
    new Promise<{ result?: T; error?: Answer["error"]; closed?: boolean }>((resolve, reject) => {
      const request = ++id;
      const timeout = setTimeout(() => {
        cleanup();
        reject(new Error(`${method} timed out`));
      }, 10_000);
      const cleanup = () => {
        clearTimeout(timeout);
        ws.removeEventListener("message", receive);
        ws.removeEventListener("close", close);
      };
      const close = () => {
        cleanup();
        resolve({ closed: true });
      };
      const receive = (event: { data: unknown }) => {
        const frame = JSON.parse(String(event.data));
        if (frame.id !== request) return;
        cleanup();
        resolve(frame);
      };
      ws.addEventListener("message", receive);
      ws.addEventListener("close", close);
      ws.send(JSON.stringify({ jsonrpc: "2.0", id: request, method, params }));
    });
}

async function bindBridge(ws: WebSocket, lead: string, worker: string) {
  const rpc = bridgeRpc(ws);
  const hello = await rpc<{ grant_maps: { binding: string } }>("hello", { protocol: PROTOCOL, machine: "desk", bridge: true, objectives: true });
  assert(hello.result?.grant_maps, hello.error?.message ?? "missing grant binding");
  const agent = { kind: "agent", harness: "cli", presence: "online", tree: "lead" };
  const endpoints = [
    { address: "local/", kind: "human", presence: "online" },
    { ...agent, address: "local/lead", incarnation: `${lead}.0`, parent_ep: null, depth: 0 },
    { ...agent, address: "local/worker", incarnation: `${worker}.0`, parent_ep: "lead", depth: 1 },
  ];
  const mirror = await rpc("mirror", { full: true, endpoints });
  assert(mirror.result, mirror.error?.message ?? "mirror failed");
  return { rpc, binding: hello.result.grant_maps.binding };
}

async function expiryStep(bundle: keyof typeof bundles) {
  const source = bundle === "old" ? bundles.old : await script(join(import.meta.dir, "worker/rollout-entry.ts"));
  const method = "list";
  const call = "bridge request at grant expiry";
  const { answer, close } = await withBundle(
    bundle,
    async ({ hub }) => {
      const expiresAt = Date.now() + 2000;
      const ws = await openBridge(hub, expiresAt);
      try {
        const rpc = bridgeRpc(ws);
        const hello = await rpc<{ grant_maps: unknown }>("hello", { protocol: PROTOCOL, machine: "expiry", bridge: true, objectives: true });
        assert(hello.result?.grant_maps, hello.error?.message ?? "missing grant binding");
        assert(Date.now() < expiresAt, "grant expired during the handshake");
        await Bun.sleep(expiresAt - Date.now() + 10);
        assert.equal(ws.readyState, 1, "bridge closed before the request");
        const closed = new Promise<number | null>((resolve) => {
          const timeout = setTimeout(() => resolve(null), 10_000);
          ws.addEventListener("close", (event) => {
            clearTimeout(timeout);
            resolve(event.code);
          });
        });
        const answer = await rpc(method, {});
        if (bundle === "old" && !answer.closed) assert.equal((await hub.fetch("https://hub.internal/test/alarm")).status, 204);
        return { answer, close: await closed };
      } finally {
        if (ws.readyState === 1) ws.close();
      }
    },
    source,
  );
  const error = answer.error?.data.code ?? null;
  console.log(JSON.stringify({ bundle, head, base, mode, objectId, call, method, answered: !answer.closed, error, close }));
  assert.notEqual(error, "unauthorized", call);
  if (bundle === "new") {
    assert.equal(close, 4001, call);
    if (!answer.closed) assert.equal(error, "unavailable", call);
  }
}

async function grantStep(bundle: keyof typeof bundles, item: string, phase: "before required review" | "with required review" | "after downgrade") {
  const before = snapshot()!;
  assert.equal(before.marked, phase !== "before required review");
  const method = "bridge_grant_map";
  const db = new Database(":memory:");
  let now = Date.now();
  try {
    const core = new RelayCore(
      { all: <T>(q: string, ...args: SqlValue[]) => db.query(q).all(...args) as T[] },
      { now: () => now, hash: sha256Hex, transaction: (fn) => db.transaction(fn)() },
    );
    core.migrate();
    core.objRefHome = () => "org";
    core.objBridge = { target: "desk", redact: false, connected: () => true, drain: () => {} };
    const lead = core.claim({ handle: "lead", harness: "cli" }).endpoint;
    const grant = core.grant({ kind: "endpoint", id: lead.id, auth: "session" }, { name: "worker", objective: { item } });
    const worker = core.claim({ handle: "worker", harness: "cli", grant: grant.token }).endpoint;
    const job = core.objGrantDue()[0]!;
    assert(core.objGrantActive(job));
    assert.equal(job.expires_at, now + LIMITS.idempotencyS * 1000);
    const { granter, ...spend } = job.spend!;
    assert.equal(granter, lead.id);
    const params = { ...spend, op_id: job.op_id, from: "lead", child: "worker", child_holder: job.holder };
    const { answer, retried, expired } = await withBundle(bundle, async ({ hub }) => {
      const ws = await openBridge(hub, job.expires_at);
      try {
        const { rpc, binding } = await bindBridge(ws, spend.from_holder!, job.holder);
        const map = () => rpc<{ endpoint: string; mapping: { item: string; address: string } }>(method, { ...params, binding });
        const answer = await map();
        if (answer.error?.data.code !== "unavailable") return { answer };
        core.objGrantRetry(job, 1000);
        now += 1000;
        const retry = core.objGrantDue()[0]!;
        assert.equal(retry.op_id, job.op_id);
        assert(core.objGrantActive(retry));
        const retried = await map();
        core.objGrantRetry(retry, 1000);
        now = job.expires_at;
        assert(!core.objGrantActive(retry));
        core.sweep();
        assert.deepEqual(core.objGrantDue(), []);
        const expired = { mapping: core.whoami(worker.id).objective ?? null };
        return { answer, retried, expired };
      } finally {
        ws.close();
      }
    });
    const after = snapshot()!;
    const error = answer.error?.data.code ?? null;
    const call = `map grant ${phase}`;
    const record = { bundle, head, base, mode, objectId, call, method, params, expires_at: job.expires_at, error, message: answer.error?.message };
    console.log(JSON.stringify({ ...record, result: answer.result, retried, expired, before, after }));
    assert.equal(after.marked, before.marked);
    if (bundle === "old" && mode === "fenced") {
      assert.equal(error, "unavailable");
      assert.match(answer.error!.message, /this home requires review support/);
      assert.equal(retried?.error?.data.code, "unavailable");
      assert.deepEqual(expired, { mapping: null });
      assert.deepEqual(after, before);
    } else {
      assert.equal(error, null);
      const result = answer.result;
      assert(result?.mapping && result.endpoint);
      assert.equal(result.mapping.address, item);
      assert.equal(after.items.find((row) => row.id === result.mapping.item)?.agent, result.endpoint);
      assert(after.receipts.some((row) => row.op_id === job.op_id));
    }
  } finally {
    db.close();
  }
}

await step("new", "create G", "obj_space_create", { slug: "g", key: "G", access: "org_write", settings: { agents_edit: "all" } });
await step("new", "create grant target", "obj_create", { space: "g", title: "before", kind: "issue" });
await step("new", "create rollback target", "obj_create", { space: "g", title: "after", kind: "issue" });
await step("new", "create marked store target", "obj_create", { space: "g", title: "marked", kind: "issue" });
await grantStep("new", "reviewco/g/G-1", "before required review");
await step("new", "create P", "obj_space_create", { slug: "p", key: "P", access: "org_write", settings: { review: reviewPolicy } });
await grantStep("new", "reviewco/g/G-3", "with required review");
await grantStep("old", "reviewco/g/G-2", "after downgrade");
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
await expiryStep("old");
await expiryStep("new");
