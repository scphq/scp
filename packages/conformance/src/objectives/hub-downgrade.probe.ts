import { Database } from "bun:sqlite";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { accessSync, constants, copyFileSync, existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, realpathSync, rmSync, statSync } from "node:fs";
import { join } from "node:path";
import { BrokerWire } from "../broker/wire";
import { waitFor } from "../targets";

const pins = {
  "2.0.1": "550f59e034d44dcc0b7e461af5042bc03c004a32",
  "2.1.0": "0929e1b84b26155a1662f9f96ac703770b53899a",
  "2.2.0": "c348837b3c19bdfe413e208d90a555cadd3c3b9a",
};
type Binary = { path: string; tag: string; sha: string; sha256: string; backend: "sqlite" | "turso" };
type Params = Record<string, unknown>;
const dbName = "relay.db";
const diagnostic = "review required: this store needs an engine with review support";
const required = { mode: "required", reviewer: "human" };
const none = { mode: "none" };
const peer = "ep_peer";
const chat = "chat_fixture";
const replay = { space: "plain", kind: "issue", title: "Q", client_id: "before-review" };
const activate = { space: "work", set: { settings: { review: required } }, reason: "Require independent review" };
const disable = { space: "work", set: { settings: { review: none } }, reason: "End independent review" };
const done = (item: string) => ({ item, set: { state: "done" } });

function binary(file: string, tag: string, sha: string, backend: Binary["backend"]): Binary {
  const path = realpathSync(file);
  accessSync(path, constants.X_OK);
  assert(statSync(path).isFile() && statSync(path).size > 0, path);
  const sha256 = createHash("sha256").update(readFileSync(path)).digest("hex");
  return { path, tag, sha, sha256, backend };
}

function artifacts() {
  const [, , file, out, commit] = process.argv;
  assert(file && out && commit, "usage: bun hub-downgrade.probe.ts CANDIDATE RELEASE_DIR CANDIDATE_COMMIT");
  const candidate = binary(file, "candidate", commit, "sqlite");
  const builds = readFileSync(join(out, "builds.log"), "utf8").split("\n");
  const releases: Binary[] = [];
  for (const [version, sha] of Object.entries(pins)) {
    const tag = `@scp-dev/cli@${version}`;
    for (const backend of ["sqlite", "turso"] as const) {
      const build = binary(join(out, `scp-broker-${version}${backend === "sqlite" ? "" : "-turso"}`), tag, sha, backend);
      assert(builds.includes(`tag=${tag} sha=${sha} sha256=${build.sha256} path=${build.path}`), `unverified build ${build.path}`);
      releases.push(build);
    }
  }
  assert.equal(new Set([candidate, ...releases].map((b) => b.sha256)).size, 7);
  return { candidate, releases };
}

function stopped<T>(dir: string, work: (db: Database) => T) {
  const db = new Database(join(dir, dbName), { readwrite: true });
  try {
    return work(db);
  } finally {
    db.close();
  }
}

function copy(source: string, dir: string) {
  mkdirSync(dir);
  for (const name of readdirSync(source)) {
    if (name === dbName || name.startsWith(`${dbName}-`)) copyFileSync(join(source, name), join(dir, name));
  }
  return dir;
}

// The WAL index is transient shared memory. Include every persistent sidecar, even an empty one.
function snapshot(dir: string) {
  const files = readdirSync(dir)
    .filter((f) => f === dbName || (f.startsWith(`${dbName}-`) && f !== "relay.db-shm"))
    .sort();
  assert(files.includes(dbName));
  return new Map(files.map((file) => [file, readFileSync(join(dir, file))]));
}

function unchanged(before: ReturnType<typeof snapshot>, after: ReturnType<typeof snapshot>) {
  assert.deepEqual([...after.keys()], [...before.keys()]);
  for (const [file, bytes] of before) {
    const found = after.get(file)!;
    assert.equal(found.length, bytes.length, `${file} length ${bytes.length} -> ${found.length}`);
    if (!bytes.equals(found)) assert.fail(`${file} changed at byte ${bytes.findIndex((v, i) => v !== found[i])}`);
  }
}

// No pinned release names the store in hello. Check the process that answered and its open file and worker threads.
function runtime(pid: number, build: Binary, dir: string) {
  const proc = `/proc/${pid}`;
  assert.equal(realpathSync(join(proc, "exe")), build.path);
  const fds = join(proc, "fd");
  assert(
    readdirSync(fds).some((fd) => {
      try {
        return realpathSync(join(fds, fd)) === join(dir, dbName);
      } catch {
        return false;
      }
    }),
    "broker has the wrong database open",
  );
  const tasks = join(proc, "task");
  const turso = readdirSync(tasks).some((tid) => {
    try {
      return readFileSync(join(tasks, tid, "comm"), "utf8").trim() === "scp-turso";
    } catch {
      return false;
    }
  });
  assert.equal(turso, build.backend === "turso", "unexpected store engine");
  if (!turso) assert(existsSync(join(dir, "relay.db-shm")), "missing SQLite WAL index");
}

type Session = { human: BrokerWire; owner: string; connect: () => Promise<BrokerWire> };
async function serve<T>(build: Binary, dir: string, run: (session: Session) => Promise<T>, env: Record<string, string> = {}, record?: Params) {
  const socket = join(dir, "relay.sock");
  assert(!existsSync(socket));
  const child = Bun.spawn([build.path, "daemon", "--idle", "600", "--policy", join(dir, "policy.json")], {
    env: {
      PATH: process.env.PATH,
      HOME: dir,
      XDG_CONFIG_HOME: dir,
      XDG_STATE_HOME: dir,
      SCP_DIR: dir,
      SCP_STORE: build.backend,
      SCP_TEST_HOOKS: "1",
      SCP_TEST_OBJ_CHAT_COMMAND: JSON.stringify(["cat"]),
      RUST_LOG: "warn",
      ...env,
    },
    stdin: "ignore",
    stdout: "ignore",
    stderr: "pipe",
  });
  const logs = new Response(child.stderr).text();
  const diagnostics: string[] = [];
  const wires: BrokerWire[] = [];
  const violations: string[] = [];
  const connect = async () => {
    const wire = await BrokerWire.connect(socket, violations);
    wires.push(wire);
    return wire;
  };
  let result: T;
  try {
    await waitFor(
      () => {
        assert(child.exitCode === null && child.signalCode === null, "startup failed");
        return existsSync(socket);
      },
      "broker startup",
      20000,
    );
    const human = await connect();
    const { endpoint, capabilities, broker } = await human.hello({ human: true, tty: true });
    assert(endpoint?.kind === "human" && endpoint.id);
    assert.equal(broker.pid, child.pid);
    assert.equal(broker.dir, dir);
    assert.equal(broker.socket, socket);
    assert(capabilities.includes("objectives") && capabilities.includes("objectives.wake"));
    assert.equal(capabilities.includes("objectives.reviews"), build.tag === "candidate");
    assert(!capabilities.includes("objectives.reviews.org"));
    runtime(child.pid, build, dir);
    result = await run({ human, owner: endpoint.id, connect });
    assert(!human.closed && child.exitCode === null && child.signalCode === null);
  } finally {
    const timer = setTimeout(() => child.kill("SIGKILL"), 10000);
    try {
      await Promise.all(wires.map((wire) => wire.close()));
    } finally {
      if (child.exitCode === null && child.signalCode === null) child.kill("SIGTERM");
      const code = await child.exited;
      clearTimeout(timer);
      const stderr = await logs;
      diagnostics.push(...stderr.split("\n").filter((line) => line.includes(diagnostic)));
      if (record) record.diagnostics = diagnostics;
      assert(code === 0 && !child.signalCode, `broker exit ${code} ${child.signalCode}: ${stderr.slice(-2000)}`);
    }
  }
  assert(!violations.some((problem) => problem.startsWith("unparseable line")), "invalid broker frame");
  return { result, stderr: await logs, diagnostics };
}

function inspect(dir: string) {
  return stopped(dir, (db) => {
    const guards = db.query("SELECT name, sql FROM sqlite_master WHERE type='trigger' AND name GLOB 'obj_review_guard_*' ORDER BY name").all();
    const tables = db
      .query<{ name: string }, []>(`SELECT name FROM sqlite_master WHERE type='table' AND
      (name GLOB 'obj_*' OR name IN ('messages','deliveries','idempotency','broker_chat_launches','topic_subs','judge_holds','judge_sent')) ORDER BY name`)
      .all();
    const rows = Object.fromEntries(tables.map(({ name }) => [name, db.query(`SELECT * FROM "${name}" ORDER BY rowid`).values()]));
    const work = db.query<{ review: string | null }, []>("SELECT json_extract(settings,'$.review') AS review FROM obj_spaces WHERE slug='work'").get()!;
    const items = db
      .query<{ id: string; child_epoch: number; review_contributors: string }, []>("SELECT id, child_epoch, review_contributors FROM obj_items ORDER BY id")
      .all();
    const marked = !!db.query("SELECT 1 FROM obj_review_policy WHERE space=''").get();
    const protection = {
      guards,
      marked,
      review: work.review === null ? null : JSON.parse(work.review),
      policy: rows.obj_review_policy,
      latest: rows.obj_review_items,
      rounds: rows.obj_reviews,
      items,
    };
    return { rows, protection };
  });
}

async function refusedDone(wire: BrokerWire, item: string) {
  const frame = await wire.call("obj_update", done(item));
  assert.equal(frame.error?.data?.code, "scope_refused");
  assert.equal(frame.error?.data?.reason, "review_required");
}

type History = { version: number; material: string; latest_id: string | null; reviews: { id: string; state: string; used_version: number | null }[] };
type Item = { id: string; version: number; title: string; state_category: string };
const history = (wire: BrokerWire, item: string) => wire.request<History>("obj_reviews", { item });

async function seed(candidate: Binary, root: string) {
  const base = join(root, "base");
  mkdirSync(base);
  const { result: ids } = await serve(candidate, base, async ({ human, owner, connect }) => {
    const agent = await connect();
    const { endpoint, token } = await agent.hello({ claim: { handle: "worker", harness: "codex" } });
    assert(endpoint?.id && token);
    await human.request("obj_space_create", { slug: "plain", key: "Q", access: "org_write" });
    const q = await human.request<Item>("obj_create", replay);
    const work = await human.request<Item>("obj_create", { space: "plain", kind: "issue", title: "Assigned", agent: endpoint.id });
    const comment = await human.request<{ id: string }>("obj_put", { type: "comment", item: q.id, body: "Remove me" });
    await human.request("obj_space_create", { slug: "work", key: "P", access: "org_write" });
    return { owner, worker: endpoint.id, token, q: q.id, work: work.id, comment: comment.id };
  });
  stopped(base, (db) => {
    db.run("INSERT INTO endpoints (id,handle,kind,harness,created_at) VALUES (?, 'peer', 'human', 'human', ?)", [peer, Date.now()]);
    db.run("UPDATE endpoints SET harness_session='fixture' WHERE id=?", [ids.worker]);
    db.run(
      `INSERT INTO obj_chats (id, space, item, started_by, harness, mode, source, endpoint, endpoint_id, launch_hash, state, at_seq, created_at, last_at)
      SELECT ?, space, id, ?, 'codex', 'seeded', ?, 'worker', ?, '', 'ready', 1, ?, ? FROM obj_items WHERE id=?`,
      [chat, ids.owner, ids.worker, ids.worker, Date.now(), Date.now(), ids.work],
    );
    assert(db.query("SELECT 1 FROM obj_idem WHERE client_id='before-review'").get());
  });
  const failed = copy(base, join(root, "failed"));
  const clean = inspect(failed);
  await serve(
    candidate,
    failed,
    async ({ human }) => {
      const frame = await human.call("obj_space_update", activate);
      assert.equal(frame.error?.data?.code, "unavailable");
      assert.equal(frame.error?.message, "the host's write failed");
    },
    { SCP_TEST_HOST_WRITE_FAILS: "required" },
  );
  assert.deepEqual(inspect(failed), clean);
  assert(!clean.protection.marked && clean.protection.guards.length === 0);

  async function populate(dir: string, enable: boolean) {
    const { result } = await serve(candidate, dir, async ({ human }) => {
      if (enable) await human.request("obj_space_update", activate);
      const parent = await human.request<Item>("obj_create", { space: "work", kind: "issue", title: "Parent" });
      const x = await human.request<Item>("obj_create", { parent: parent.id, kind: "issue", title: "X" });
      const y = await human.request<Item>("obj_create", { parent: parent.id, kind: "issue", title: "Y" });
      if (!enable) return { parent: parent.id, x: x.id, y: y.id, round: "" };
      await refusedDone(human, x.id);
      const pins = await history(human, y.id);
      const { review } = await human.request<{ review: { id: string } }>("obj_review_request", {
        item: y.id,
        reviewer: peer,
        if_version: pins.version,
        if_material: pins.material,
        if_review: pins.latest_id,
      });
      return { parent: parent.id, x: x.id, y: y.id, round: review.id };
    });
    return result;
  }

  const never = copy(base, join(root, "never"));
  const control = await populate(never, false);
  const unmarked = inspect(never);
  assert(!unmarked.protection.marked && unmarked.protection.guards.length === 0);
  const active = copy(base, join(root, "active"));
  const items = await populate(active, true);
  // Bind the terminal privately on a stopped copy. The candidate still authorizes and records the decision.
  function terminal(from: string, to: string, handle: string) {
    stopped(active, (db) => {
      db.transaction(() => {
        db.run("UPDATE endpoints SET handle=? WHERE id=? AND handle='_human'", [handle, from]);
        db.run("UPDATE endpoints SET handle='_human' WHERE id=?", [to]);
      })();
    });
  }
  terminal(ids.owner, peer, "author");
  await serve(candidate, active, async ({ human, owner }) => {
    assert.equal(owner, peer);
    const { review } = await human.request<{ review: { state: string; reviewer: string } }>("obj_review_decide", {
      item: items.y,
      review: items.round,
      decision: "approved",
    });
    assert.equal(review.state, "approved");
    assert.equal(review.reviewer, peer);
  });
  terminal(peer, ids.owner, "peer");
  const original = inspect(active);
  assert(original.protection.marked && original.protection.guards.length === 3);
  assert.deepEqual(original.protection.review, required);
  assert(original.protection.items.some((item) => item.child_epoch > 0));
  const disabled = copy(active, join(root, "disabled"));
  await serve(candidate, disabled, async ({ human }) => {
    await human.request("obj_space_update", disable);
    const { events } = await human.request<{ events: { changes?: { reason?: { to: string }; review?: { to: { mode: string } } } }[] }>("obj_events", {
      space: "work",
    });
    assert(events.some((e) => e.changes?.reason?.to === disable.reason && e.changes.review?.to.mode === "none"));
  });
  const off = inspect(disabled);
  assert(off.protection.marked);
  assert.deepEqual(off.protection.review, none);
  assert.deepEqual(off.protection.guards, original.protection.guards);
  const repaired = copy(active, join(root, "repaired"));
  stopped(repaired, (db) => {
    db.run("DROP TRIGGER obj_review_guard_v1_done");
    db.run("DROP TRIGGER obj_review_guard_v1_insert");
    db.run("CREATE TRIGGER obj_review_guard_v1_insert BEFORE INSERT ON obj_items BEGIN SELECT 1; END");
  });
  assert.equal(inspect(repaired).protection.guards.length, 2);
  await serve(candidate, repaired, async ({ human }) => refusedDone(human, items.x));
  assert.deepEqual(inspect(repaired), original);
  const trigger = copy(active, join(root, "trigger"));
  stopped(trigger, (db) => db.run("DELETE FROM obj_review_policy WHERE space=''"));
  assert(!inspect(trigger).protection.marked);
  const bare = copy(trigger, join(root, "bare"));
  stopped(bare, (db) => {
    for (const name of ["done", "insert", "settings"]) db.run(`DROP TRIGGER obj_review_guard_v1_${name}`);
  });
  assert.equal(inspect(bare).protection.guards.length, 0);
  return { ids, items, control, dirs: { never, failed, active, disabled, repaired, trigger, bare } };
}

type Fixture = Awaited<ReturnType<typeof seed>>;
type Store = keyof Fixture["dirs"];
type Attempt = {
  name: string;
  method: string;
  params: Params;
  guard?: boolean;
  op?: number;
  agent?: boolean;
  live?: boolean;
  internal?: boolean;
};

function cases(fixture: Fixture, store: Store): Attempt[] {
  const { q, work, worker, comment } = fixture.ids;
  const { parent, x, y } = store === "never" ? fixture.control : fixture.items;
  const topic = "local/#obj.work.2";
  const close = { method: "obj_update", params: { ...done(x), client_id: "close-once" } };
  const host = ["obj_grant_map", "obj_ask_sent", "obj_answered", "obj_chat_unsend", "obj_chat_sent", "obj_idem_store", "obj_chat_failed"];
  return [
    { name: "pre-marker-replay", method: "obj_create", params: replay },
    { name: "close-Q", method: "obj_update", params: done(q) },
    { name: "create-space", method: "obj_space_create", params: { slug: "another", key: "NEW" } },
    { name: "rename-space", method: "obj_space_update", params: { space: "work", set: { name: "Renamed" } } },
    { name: "member", method: "obj_space_member", params: { space: "plain", principal: worker, role: "member" } },
    { name: "open-create", method: "obj_create", params: { space: "work", kind: "issue", title: "Open" } },
    { name: "edit-X", method: "obj_update", params: { item: x, set: { title: "Edited" } } },
    { name: "close-Y", method: "obj_update", params: done(y) },
    { name: "claim", method: "obj_claim", params: { item: q }, agent: true },
    { name: "release", method: "obj_release", params: { agent: "local/worker", to: "none" } },
    { name: "comment", method: "obj_put", params: { item: x, type: "comment", body: "Progress" } },
    { name: "remove", method: "obj_rm", params: { type: "comment", id: comment } },
    { name: "subscription", method: "obj_subscribe", params: { item: x, on: false } },
    { name: "mark", method: "obj_inbox_mark", params: { all: true, read: true } },
    { name: "ask", method: "obj_ask", params: { item: work, text: "Ready?" }, live: true },
    { name: "wake", method: "obj_wake", params: { item: work, note: "Check" }, live: true },
    { name: "start", method: "obj_chat_start", params: { item: work, mode: "seeded" }, live: true },
    { name: "send", method: "obj_chat_send", params: { chat, text: "Check" }, live: true },
    { name: "end", method: "obj_chat_end", params: { chat } },
    { name: "state", method: "obj_chat_state", params: { chat, state: "failed", reason: "Fixture stopped" }, agent: true },
    { name: "reply", method: "obj_chat_reply", params: { chat, text: "Ready" }, agent: true },
    { name: "subscribe", method: "subscribe", params: { topic } },
    { name: "unsubscribe", method: "unsubscribe", params: { topic } },
    { name: "mute", method: "mute", params: { topic, muted: true } },
    { name: "batch", method: "obj_batch", params: { ops: [{ method: "obj_update", params: { item: q, set: { priority: 2 } } }] } },
    { name: "completed-create", method: "obj_create", params: { space: "work", kind: "issue", title: "Done", state: "done" }, guard: true },
    { name: "close-X", ...close, guard: true },
    { name: "close-replay", ...close, guard: true },
    {
      name: "edit-close",
      method: "obj_batch",
      params: { ops: [{ method: "obj_update", params: { item: x, set: { title: "Edited" } } }, close] },
      guard: true,
      op: 1,
    },
    { name: "settings-loss", method: "obj_space_update", params: { space: "work", set: { settings: { update_stale_days: 17 } } }, guard: true },
    {
      name: "sixty",
      method: "obj_batch",
      params: {
        client_id: "batch-sixty",
        ops: Array.from({ length: 60 }, (_, i) => ({
          method: "obj_create",
          params: { parent, kind: "issue", title: `Issue ${i}`, state: i === 59 ? "done" : "todo" },
        })),
      },
      guard: true,
      op: 59,
    },
    // No socket caller can be the host. Check that the fence precedes the engine's host-only check.
    ...host.map((method) => ({ name: method, method, params: {}, internal: true })),
  ];
}

async function verifyCandidate(candidate: Binary, dir: string, fixture: Fixture, disabled: boolean) {
  const { x, y, round } = fixture.items;
  await serve(candidate, dir, async ({ human, owner }) => {
    assert.equal(owner, fixture.ids.owner);
    const first = await history(human, y);
    assert.equal(first.latest_id, round);
    assert.equal(first.reviews.length, 1);
    assert.equal(first.reviews[0]!.state, disabled ? "dismissed" : "approved");
    assert.equal(first.reviews[0]!.used_version, null);
    if (disabled) {
      const current = await human.request<Item>("obj_get", { item: x });
      if (current.state_category !== "completed") assert.equal((await human.request<Item>("obj_update", done(x))).state_category, "completed");
      await human.request("obj_space_update", activate);
      await human.request("obj_update", { item: x, set: { state: "todo" } });
    }
    await refusedDone(human, x);
    const approved = await human.request<Item>("obj_get", { item: y });
    if (approved.state_category === "completed") await human.request("obj_update", { item: y, set: { state: "todo" } });
    if (disabled) {
      await refusedDone(human, y);
      return;
    }
    const used = await human.request<Item>("obj_update", done(y));
    assert.equal(used.state_category, "completed");
    assert.equal((await history(human, y)).reviews[0]!.used_version, used.version);
    await human.request("obj_update", { item: y, set: { state: "todo" } });
    await refusedDone(human, y);
    const last = await history(human, y);
    assert.equal(last.reviews.length, 1);
    assert.equal(last.reviews[0]!.id, round);
    assert.equal(last.reviews[0]!.used_version, used.version);
  });
}

function expectSuccess(test: Attempt, result: unknown, fixture: Fixture) {
  assert(result && typeof result === "object", `invalid ${test.method} response`);
  const answer = result as Params;
  switch (test.name) {
    case "pre-marker-replay":
      assert.equal(answer.id, fixture.ids.q);
      break;
    case "completed-create":
    case "close-X":
    case "close-Y":
    case "close-Q":
    case "close-replay":
      assert.equal(answer.state_category, "completed");
      break;
    case "edit-close":
    case "sixty": {
      const results = answer.results as Item[];
      assert.equal(results.length, test.op! + 1);
      assert.equal(results.at(-1)?.state_category, "completed");
      break;
    }
    case "claim":
      assert.equal(answer.agent, fixture.ids.worker);
      break;
    case "release":
      assert.equal(answer.moved, 1);
      break;
    case "ask":
      assert.equal(typeof answer.message, "string");
      break;
    case "wake":
      assert.equal(answer.outcome, "live");
      break;
    case "settings-loss":
      assert.equal((answer.settings as Params).update_stale_days, 17);
      break;
  }
}

function hasFence(build: Binary) {
  return build.sha === pins["2.1.0"] || build.sha === pins["2.2.0"];
}

function reviewRefusal(build: Binary, store: Store, test: Attempt) {
  if (build.sha !== pins["2.2.0"] || (store !== "bare" && store !== "trigger")) return;
  // Only the probe leaves review enabled without host support, so the 2.2.0 engine
  // requires review for completed creates and reports a storage failure for closes,
  // refusing batches at the first op.
  switch (test.name) {
    case "completed-create":
      return "review-required";
    case "close-X":
    case "close-replay":
    case "edit-close":
    case "sixty":
      return "store-failure";
  }
}

async function exercise(candidate: Binary, build: Binary, fixture: Fixture, store: Store, test: Attempt, dir: string, record: Params) {
  const marked = store === "active" || store === "repaired" || store === "disabled";
  const fence = marked && hasFence(build);
  // Both 2.1.0 and 2.2.0 merge unknown settings. Without the marker this does not remove review.
  const merges = test.name === "settings-loss" && hasFence(build);
  const guarded = test.guard && !merges && (store === "trigger" || store === "active" || store === "repaired");
  const expected = reviewRefusal(build, store, test) ?? (fence ? "fence" : guarded ? "trigger" : test.internal ? "host-only" : "success");
  record.expected = expected;
  if (!test.method.startsWith("obj_")) {
    // Topic dispatch touches last_seen even on refusal. Leave connection changes and every objectives write observable.
    stopped(dir, (db) =>
      db.run(`CREATE TRIGGER fixture_seen BEFORE UPDATE OF last_seen ON endpoints
      WHEN OLD.handle='_human' AND NEW.connections=OLD.connections BEGIN SELECT RAISE(IGNORE); END`),
    );
  }
  const before = inspect(dir);
  const responses: Params[] = [];
  record.responses = responses;
  const count = test.name === "close-replay" ? 2 : 1;
  const { stderr, diagnostics } = await serve(
    build,
    dir,
    async ({ human, owner, connect }) => {
      assert.equal(owner, fixture.ids.owner);
      let agent: BrokerWire | undefined;
      if (test.agent || test.live) {
        agent = await connect();
        const session = await agent.hello({ resume: fixture.ids.token });
        assert.equal(session.endpoint?.id, fixture.ids.worker);
      }
      const caller = test.agent ? agent! : human;
      const read = async () => {
        const q = await caller.request<Item>("obj_get", { item: fixture.ids.q });
        assert.equal(q.id, fixture.ids.q);
        assert.equal(q.title, "Q");
      };
      await human.request("obj_watch", {});
      await read();
      if (store !== "failed") {
        const item = store === "never" ? fixture.control.x : fixture.items.x;
        assert.equal((await human.request<Item>("obj_get", { item })).id, item);
      }
      const wires = agent ? [human, agent] : [human];
      let last: unknown;
      for (let i = 0; i < count; i++) {
        const baseline = snapshot(dir);
        await Bun.sleep(30);
        const offsets = wires.map((wire) => wire.frames.length);
        const start = snapshot(dir);
        const frame = await caller.call(test.method, test.params, { unchecked: test.internal === true, timeoutMs: 30000 });
        const end = snapshot(dir);
        const response: Params = frame.error ? { error: frame.error } : { success: true };
        responses.push(response);
        await read();
        response.read = true;
        if (expected !== "success" || test.name === "pre-marker-replay") {
          response.bytes = Object.fromEntries([...start].map(([file, data]) => [file, data.length]));
          unchanged(baseline, start);
          unchanged(start, end);
        }
        if (expected !== "success") {
          assert(frame.error, `accepted ${expected} write`);
          assert.equal(frame.error.code, -32000);
          if (expected === "review-required") {
            assert.equal(frame.error.data?.code, "scope_refused");
            assert.equal(frame.error.data?.reason, "review_required");
            assert.equal(frame.error.message, "An independent review is required");
          } else {
            assert.equal(frame.error.data?.code, expected === "host-only" ? "unauthorized" : "unavailable");
          }
          if (expected === "store-failure") {
            assert.equal(frame.error.data?.retry_after, 1);
            assert.equal(frame.error.message, `${test.op === undefined ? "" : "op 0: "}the objectives store failed`);
            if (test.op !== undefined) assert.equal(frame.error.data?.op, 0);
          }
          if (expected === "fence") assert.equal(frame.error.message, "this home requires review support");
          if (expected === "trigger") {
            assert.equal(frame.error.message, `${test.op === undefined ? "" : `op ${test.op}: `}the objectives store failed`);
            assert.equal(frame.error.data?.op, test.op);
          }
        } else {
          assert(!frame.error, JSON.stringify(frame.error));
          expectSuccess(test, frame.result, fixture);
          if (i) assert.deepEqual(frame.result, last);
          last = frame.result;
        }
        if (expected !== "success") {
          for (const [index, wire] of wires.entries()) {
            assert.deepEqual(
              wire.frames
                .slice(offsets[index])
                .filter((f) => f.method !== undefined)
                .map((f) => f.method),
              [],
            );
          }
        }
      }
    },
    {},
    record,
  );
  if (expected === "trigger") assert(diagnostics.length >= count, `missing trigger diagnostic: ${stderr.slice(-1500)}`);
  else assert.equal(diagnostics.length, 0);
  const after = inspect(dir);
  if (expected !== "success" || test.name === "pre-marker-replay") assert.deepEqual(after, before);
  if (merges && (store === "trigger" || store === "bare")) assert.deepEqual(after.protection, before.protection);
  if (store === "bare" && test.name === "settings-loss" && !merges) assert.equal(after.protection.review, null);
  if (marked && expected === "success") {
    const { items, review, ...rest } = before.protection;
    const { items: later, review: actual, ...preserved } = after.protection;
    assert.deepEqual(preserved, rest);
    if (store === "disabled" && test.name === "settings-loss") {
      record.storedReview = actual;
      assert.deepEqual(actual ?? none, none);
    } else assert.deepEqual(actual, review);
    for (const item of items)
      assert.deepEqual(
        later.find((other) => other.id === item.id),
        item,
        "lost epoch or contributors",
      );
    await verifyCandidate(candidate, dir, fixture, store === "disabled");
    record.candidate = store === "disabled" ? "reactivated" : "consumed-once";
  }
}

let passed = 0;
let failed = 0;
async function check(meta: Params, run: (record: Params) => Promise<void>) {
  const record = { ...meta };
  try {
    await run(record);
    passed++;
    console.log(JSON.stringify({ ...record, ok: true }));
  } catch (error) {
    failed++;
    console.log(
      JSON.stringify({ ...record, ok: false, error: String(error).slice(0, 2000), stack: error instanceof Error ? error.stack?.slice(-1000) : undefined }),
    );
  }
}

async function main() {
  const { candidate, releases } = artifacts();
  const root = mkdtempSync("/tmp/scp-downgrade-");
  try {
    const fixture = await seed(candidate, root);
    await check({ build: candidate, store: "active", name: "approval" }, async () => {
      await verifyCandidate(candidate, copy(fixture.dirs.active, join(root, "approval")), fixture, false);
    });
    for (const build of releases) {
      for (const store of ["never", "failed", "bare", "trigger", "active", "disabled", "repaired"] as const) {
        for (const test of cases(fixture, store)) {
          if (store === "failed" && test.name !== "close-Q") continue;
          if ((store === "bare" || store === "trigger") && !test.guard) continue;
          if (test.internal && !hasFence(build)) continue;
          const dir = join(root, "case");
          await check({ build, store, name: test.name, rpc: test.method }, async (record) => {
            try {
              copy(fixture.dirs[store], dir);
              await exercise(candidate, build, fixture, store, test, dir, record);
            } finally {
              rmSync(dir, { recursive: true, force: true });
            }
          });
        }
      }
    }
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

try {
  await main();
} catch (error) {
  failed++;
  console.log(JSON.stringify({ name: "setup", ok: false, error: String(error), stack: error instanceof Error ? error.stack : undefined }));
}
console.log(JSON.stringify({ summary: true, passed, failed }));
if (failed || !passed) process.exitCode = 1;
