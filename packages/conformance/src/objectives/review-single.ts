import { Database } from "bun:sqlite";
import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { join } from "node:path";
import { ObjectivesClient, type ObjContext, type ObjItemFields, type ObjReviewPolicy, type ObjSpaceSettings } from "@scp-dev/core";
import { BrokerFixture } from "../broker/suite";
import { BrokerTarget } from "../broker/target";
import { resetViolations, violations } from "../broker/wire";
import type { Connection } from "./targets";

export const required = { mode: "required", reviewer: "human" } as const;
const none = { mode: "none" } as const;
export const opt = { reviews: true };

export async function refused(call: Promise<unknown>, code: string, detail: Record<string, unknown> = {}) {
  await expect(call).rejects.toMatchObject({ data: { code, ...detail } });
}

function gated(call: Promise<unknown>, reason = "review_required") {
  return refused(call, "scope_refused", { reason });
}

function digest(title: string, body = "", links: [string, string | null][] = [], epoch = 0) {
  return createHash("sha256")
    .update(JSON.stringify(["review-v1", title, body, links, String(epoch)]))
    .digest("hex");
}

export function registerBrokerReviewHistory(label: string, engine: string, serves: boolean) {
  describe(`contributor history [${label}]`, () => {
    let broker: BrokerFixture;
    let c: ObjectivesClient;

    async function start() {
      await broker.target.start();
      const human = await broker.human();
      expect(human.hello.capabilities.includes("objectives.reviews")).toBe(serves);
      c = new ObjectivesClient((method, params) => human.request(method, params));
    }

    async function seed(write: (db: Database) => void) {
      await broker.closeWires();
      await broker.target.stop();
      const db = new Database(join(broker.target.dir, "relay.db"), { readwrite: true });
      try {
        db.transaction(write)(db);
      } finally {
        db.close();
      }
      await start();
    }

    function mark(db: Database, item: string) {
      const sql = "UPDATE obj_items SET review_contributors = json_insert(review_contributors, '$[#]', '!unknown-controller') WHERE id = ?";
      expect(db.query(sql).run(item).changes).toBe(1);
    }

    function peer(db: Database) {
      db.run("INSERT INTO endpoints (id, handle, kind, created_at) VALUES ('ep_peer', 'peer', 'human', ?)", [Date.now()]);
    }

    async function request(item: string) {
      const { version, material, latest_id } = await c.reviews(item);
      return c.reviewRequest(item, "ep_peer", { if_version: version, if_material: material, if_review: latest_id });
    }

    beforeEach(async () => {
      resetViolations();
      broker = new BrokerFixture(new BrokerTarget(engine));
      await start();
    });
    afterEach(async () => {
      await broker.closeWires();
      await broker.target.dispose();
      expect(violations.splice(0)).toEqual([]);
    });

    test("a marked item still reaches Done on a home that never required review", async () => {
      const { id: space } = await c.spaceCreate({ slug: "work", key: "WK" });
      const { id } = await c.create({ space, kind: "issue", title: "Ordinary" });
      await seed((db) => mark(db, id));
      expect(await c.get(id)).not.toHaveProperty("review_contributors");
      expect((await c.update(id, { state: "done" })).state_category).toBe("completed");
    });

    if (!serves) return;

    async function blockedByContributor(item: string) {
      await expect(request(item)).rejects.toMatchObject({
        frame: {
          error: {
            data: { code: "scope_refused", reason: "review_ineligible" },
            message: "A contributor to this item could not be identified, so it cannot be approved. Open a new item for this work.",
          },
        },
      });
      expect(await c.reviews(item)).toMatchObject({ latest_id: null, reviews: [] });
    }

    test("an unknown contributor blocks an otherwise eligible peer without opening a round", async () => {
      const { id: space } = await c.spaceCreate({ slug: "work", key: "WK", access: "org_write", settings: { review: required } });
      const clean = await c.create({ space, kind: "issue", title: "Known" });
      const marked = await c.create({ space, kind: "issue", title: "Unknown" });
      await seed((db) => {
        peer(db);
        mark(db, marked.id);
      });
      expect((await request(clean.id)).review.state).toBe("requested");
      await blockedByContributor(marked.id);
    });

    test("remote owners and agents on local items have no proven controller", async () => {
      const { id: space } = await c.spaceCreate({ slug: "work", key: "WK", access: "org_write", settings: { review: required } });
      await seed((db) => {
        peer(db);
        const sql = "INSERT INTO endpoints (id, handle, kind, created_at, remote) VALUES (?, ?, ?, ?, ?)";
        db.run(sql, ["ep_far", "_r_ep_far", "human", Date.now(), "desk/"]);
        db.run(sql, ["ep_worker", "_r_ep_worker", "agent", Date.now(), "desk/worker"]);
      });
      const owned = await c.create({ space, kind: "issue", title: "Remote owner", owner: "ep_far" });
      expect(owned.owner).toBe("ep_far");
      const assigned = await c.create({ space, kind: "issue", title: "Remote agent" });
      expect((await c.update(assigned.id, { agent: "desk/worker" })).agent).toBe("ep_worker");
      await c.update(owned.id, { owner: null });
      await c.update(assigned.id, { agent: null });
      await seed((db) => {
        const ids = db.query<{ review_contributors: string }, [string]>("SELECT review_contributors FROM obj_items WHERE id = ?");
        for (const { id, creator } of [owned, assigned]) {
          expect(JSON.parse(ids.get(id)!.review_contributors).sort()).toEqual(["!unknown-controller", creator]);
        }
      });
      await blockedByContributor(owned.id);
      await blockedByContributor(assigned.id);
    });

    test("an unused approval survives loss of the worker endpoint on restart", async () => {
      const worker = await broker.agent("worker");
      const { id: space } = await c.spaceCreate({ slug: "work", key: "WK", access: "org_write", settings: { review: required } });
      const { id } = await c.create({ space, kind: "issue", title: "Ready", agent: worker.id });
      await seed(peer);
      const { review } = await request(id);
      await seed((db) => {
        // The broker's terminal can act only as the local human.
        const sql = "UPDATE obj_reviews SET state = 'approved', decision = 'approved', decided_at = ? WHERE id = ? AND state = 'requested'";
        expect(db.query(sql).run(Date.now(), review.id).changes).toBe(1);
        expect(db.query("DELETE FROM endpoints WHERE id = ? AND kind = 'agent'").run(worker.id).changes).toBe(1);
      });
      const approved = { id: review.id, state: "approved", dismissal: null, used_version: null };
      expect((await c.reviews(id)).reviews).toMatchObject([approved]);
      const done = await c.update(id, { state: "done" });
      expect(done.state_category).toBe("completed");
      expect((await c.reviews(id)).reviews).toMatchObject([{ ...approved, used_version: done.version }]);
    });
  });
}

export function registerSingleReview(label: string, open: () => Promise<Connection>) {
  const ids: string[] = [];
  describe(`portable independent review [${label}]`, () => {
    function single(name: string, run: () => Promise<void>) {
      ids.push(name.split(" ", 1)[0]!);
      test(name, run, 30_000);
    }
    let parts: string[];
    let c: ObjectivesClient;
    let connection: Connection;

    function space(review?: ObjReviewPolicy, settings: Partial<ObjSpaceSettings> = {}) {
      const tag = crypto.randomUUID().slice(0, 8);
      return c.spaceCreate({ slug: `review-${tag}`, key: `R${tag.toUpperCase()}`, settings: review ? { ...settings, review } : settings });
    }

    function policy(space: string, review: ObjReviewPolicy) {
      return c.spaceUpdate(space, { settings: { review } }, { reason: "Change review requirements" });
    }

    function malformed(method: string, params: Record<string, unknown>) {
      return refused(connection.raw(method, params), "invalid_params");
    }

    async function pins(item: string) {
      const { version, material, latest_id } = await c.reviews(item);
      return { if_version: version, if_material: material, if_review: latest_id };
    }

    async function material(item: string) {
      const view = await c.get(item, [], opt);
      return view.review!.material;
    }

    beforeEach(async () => {
      resetViolations();
      connection = await open();
      ({ parts, client: c } = connection);
      if (!label.startsWith("provider")) expect(parts).toContain("objectives");
      expect(parts).toContain("objectives.reviews");
      if (label === "broker:rust" || label === "broker:rust-turso") expect(parts).not.toContain("objectives.reviews.org");
      expect(parts).toContain("objectives.wake");
    });
    afterEach(async () => {
      await connection?.close();
      expect(violations.splice(0)).toEqual([]);
    });

    single("S01 missing and explicit none preserve ordinary Done and legacy reads", async () => {
      for (const review of [undefined, none]) {
        const { address } = await space(review);
        const item = await c.create({ space: address, kind: "issue", title: "Ordinary" });
        expect(item).not.toHaveProperty("review");
        expect((await c.spaces({ space: address })).spaces[0]!.settings).not.toHaveProperty("review");
        expect((await c.spaces({ space: address, ...opt })).spaces[0]!.settings.review).toEqual(none);
        expect(await c.get(item.id)).not.toHaveProperty("review");
        expect((await c.items({ space: address })).items[0]).not.toHaveProperty("review");
        const summary = { ...none, latest: null, material: digest(item.title) };
        expect((await c.get(item.id, [], opt)).review).toEqual(summary);
        if (parts.includes("objectives.context")) {
          expect((await c.context(item.id)).item).not.toHaveProperty("review");
          expect((await c.context(item.id, opt)).item.review).toEqual(summary);
          expect((await c.call<ObjContext>("obj_get", { item: item.id, view: "decision", ...opt })).item.review).toEqual(summary);
        }
        const done = await c.update(item.id, { state: "done" });
        expect(done.state_category).toBe("completed");
        expect(done).not.toHaveProperty("review");
      }
    });

    single("S02 policy classes, stable default, omission, replacement and validation", async () => {
      for (const reviewer of ["orchestrator", "human", "either"] as const) {
        const review = { mode: "required", reviewer } as const;
        expect((await space(review)).settings.review).toEqual(review);
      }
      const s = await space({ ...required, default_reviewer: "me" });
      const resolved = { ...required, default_reviewer: s.created_by };
      expect(s.settings.review).toEqual(resolved);
      await c.spaceUpdate(s.id, { settings: { fleet: false } });
      const read = async () => (await c.spaces({ space: s.id, ...opt })).spaces[0]!.settings.review;
      expect(await read()).toEqual(resolved);
      expect((await policy(s.id, required)).settings.review).toEqual(required);
      for (const review of [
        null,
        [],
        { mode: "required" },
        { ...required, reviewer: "agent" },
        { ...required, waiver: true },
        { ...none, reviewer: "human" },
        { ...none, default_reviewer: "me" },
        ...[null, ["me"], "contact:remote"].map((default_reviewer) => ({ ...required, default_reviewer })),
      ])
        await malformed("obj_space_update", { space: s.id, set: { settings: { review } }, reason: "Change policy" });
      await gated(policy(s.id, { mode: "required", reviewer: "orchestrator", default_reviewer: "me" }), "review_ineligible");
      await refused(policy(s.id, { ...required, default_reviewer: "ep_missing" }), "not_found");
      expect(await read()).toEqual(required);
    });

    single("S03 standalone audited policy changes replay once and disabling permits close", async () => {
      const s = await space(required);
      const item = await c.create({ space: s.id, kind: "issue", title: "Waiting" });
      await gated(c.update(item.id, { state: "done" }));
      const set = { settings: { review: none } };
      const reason = "Finish without a second member";
      await refused(c.spaceUpdate(s.id, set), "invalid_params");
      await malformed("obj_space_update", { space: s.id, set, reason: "  " });
      await refused(c.spaceUpdate(s.id, { ...set, name: "Mixed" }, { reason }), "invalid_params");
      await refused(c.batch([{ method: "obj_space_update", params: { space: s.id, set, reason } }]), "invalid_params", { op: 0 });
      const disable = () => c.spaceUpdate(s.id, set, { reason, client_id: `disable-${s.id}` });
      const changed = await disable();
      expect(changed.settings.review).toEqual(none);
      expect(await disable()).toEqual(changed);
      const events = (await c.events(s.id)).events.filter((e) => e.type === "space" && e.changes?.review);
      expect(events).toHaveLength(2);
      expect(events[0]).toMatchObject({ actor: s.created_by, changes: { review: { from: none, to: required } } });
      expect(events[1]).toMatchObject({ actor: s.created_by, changes: { review: { from: required, to: none }, reason: { from: null, to: reason } } });
      expect((await c.update(item.id, { state: "done" })).state_category).toBe("completed");
    });

    single("S04 one human cannot review their work or bypass review as admin", async () => {
      const s = await space(required);
      const { id } = await c.create({ space: s.id, kind: "issue", title: "No peer" });
      const before = await c.get(id, [], opt);
      const history = await c.events(s.id);
      const inbox = await c.inbox();
      for (const reviewer of ["me", s.created_by]) await gated(c.reviewRequest(id, reviewer, await pins(id)), "review_ineligible");
      await gated(c.update(id, { state: "done" }));
      expect(await c.reviews(id)).toMatchObject({ reviews: [], latest_id: null });
      expect(before).not.toHaveProperty("review_contributors");
      expect(before).not.toHaveProperty("child_epoch");
      expect(before.review).toEqual({ mode: "required", material: digest(before.title), latest: null });
      expect(await c.get(id, [], opt)).toEqual(before);
      expect(await c.events(s.id)).toEqual(history);
      expect(await c.inbox()).toEqual(inbox);
    });

    single("S05 empty history, review filters and decisions without a round", async () => {
      const { id } = await space(required);
      const item = await c.create({ space: id, kind: "issue", title: "Check", state: "in_review" });
      const view = await c.get(item.id, [], opt);
      expect(await c.reviews(item.id)).toEqual({
        reviews: [],
        cursor: null,
        principals: {},
        version: view.version,
        material: view.review!.material,
        latest_id: null,
      });
      for (const filter of ["review:none reviewer:null", { field: "review", op: "eq", value: "none" }, { field: "reviewer", op: "null" }] as const) {
        const page = await c.items({ space: id, filter, ...opt });
        expect(page.items.map((row) => row.id)).toEqual([item.id]);
        expect(page.items[0]!.review).toEqual(view.review!);
      }
      for (const filter of ["review:requested", "reviewer:me", { field: "reviewer", op: "not_null" }] as const)
        expect((await c.items({ space: id, filter, ...opt })).items).toEqual([]);
      const decisions = await c.items({ space: id, view: "decisions", ...opt });
      expect(decisions.items.map((row) => [row.id, row.decision_reason])).toEqual([[item.id, "review"]]);
    });

    single("S06 request guards precede self-exclusion and round fields are server-owned", async () => {
      const s = await space(required);
      const { id } = await c.create({ space: s.id, kind: "issue", title: "Pin" });
      const pin = await pins(id);
      const live = await c.update(id, { priority: 2 });
      await refused(c.reviewRequest(id, "me", pin), "conflict", { version: live.version });
      const current = await pins(id);
      await gated(c.reviewRequest(id, "me", { ...current, if_material: "0".repeat(64) }), "review_stale");
      await gated(c.reviewRequest(id, "me", { ...current, if_review: "rvw_missing" }), "review_stale");
      await refused(c.reviewDecide(id, "rvw_missing", "approved"), "not_found");
      for (const extra of [{ requested_by: "me" }, { generation: 1 }, { used_version: 2 }, { if_review: undefined }, { if_material: "A".repeat(64) }])
        await malformed("obj_review_request", { item: id, reviewer: "me", ...current, ...extra });
      await malformed("obj_review_decide", { item: id, review: "rvw_missing", decision: "approved", reviewer: "me" });
      await malformed("obj_update", { item: id, set: { review: { state: "approved" } } });
    });

    single("S07 all item kinds require approval even for custom completed states and legacy calls", async () => {
      const s = await space(required);
      const custom = await c.put("state", { space: s.id, name: "Shipped", category: "completed", needs_human: true });
      const issue = await c.create({ space: s.id, kind: "issue", title: "Parent" });
      for (const item of [
        issue,
        await c.create({ parent: issue.id, kind: "issue", title: "Child" }),
        await c.create({ space: s.id, kind: "project", title: "Project" }),
        await c.create({ space: s.id, kind: "initiative", title: "Initiative" }),
      ]) {
        const close: ObjItemFields = item.kind === "issue" ? { state: "done" } : { status: "completed" };
        await gated(c.update(item.id, close));
        await gated(c.update(item.id, close, { if_version: item.version }));
        if (item.kind === "issue") await gated(c.update(item.id, { state: custom.id }));
        await refused(c.update(item.id, { ...close, priority: item.priority }), "invalid_params");
        expect(await c.get(item.id)).toMatchObject({ version: item.version, state_category: item.state_category });
      }
    });

    single("S08 completed creates, imports, template children and unsafe defaults are refused", async () => {
      const s = await space(required);
      const issue = { kind: "issue", space: s.id, title: "Imported", state: "done" } as const;
      await gated(c.create(issue));
      await gated(c.create({ ...issue, ext_key: "source:7", created_at: "2020-01-01T00:00:00Z" }));
      const template = await c.put("template", {
        space: s.id,
        name: "Release",
        kind: "project",
        children: [
          { kind: "issue", title: "Check" },
          { kind: "issue", title: "Shipped", state: "done" },
        ],
      });
      const before = await c.events(s.id);
      await gated(c.create({ space: s.id, template: template.id, kind: "project", title: "Roll back" }));
      expect((await c.items({ space: s.id, include_archived: true })).items).toEqual([]);
      expect(await c.events(s.id)).toEqual(before);
      for (const key of ["default_state", "triage_state"] as const) {
        const unsafe = { [key]: "done" };
        await refused(space(required, unsafe), "invalid_params");
        await refused(c.spaceUpdate(s.id, { settings: unsafe }), "invalid_params");
        const legacy = await space(none, unsafe);
        await refused(policy(legacy.id, required), "invalid_params");
        expect((await c.spaces({ space: legacy.id, ...opt })).spaces[0]!.settings.review).toEqual(none);
        const state = await c.put("state", { space: s.id, name: key, category: "unstarted" });
        await c.spaceUpdate(s.id, { settings: { [key]: state.id } });
        await refused(c.put("state", { space: s.id, id: state.id, category: "completed" }), "invalid_params");
      }
    });

    single("S09 moving an occupied state to completed preserves the state and every item on refusal", async () => {
      const { id } = await space(required);
      const state = await c.put("state", { space: id, name: "Testing", category: "started" });
      for (const title of ["First", "Second"]) await c.create({ space: id, kind: "issue", state: state.id, title });
      const states = await c.states(id);
      const items = await c.items({ space: id, ...opt });
      const events = await c.events(id);
      await gated(c.rm("state", state.id, { space: id, move_to: "done" }));
      expect(await c.states(id)).toEqual(states);
      expect(await c.items({ space: id, ...opt })).toEqual(items);
      expect(await c.events(id)).toEqual(events);
    });

    single("S10 cancel, duplicate, archive, restore, reopen and protect already completed material", async () => {
      const s = await space();
      const create = (title: string) => c.create({ space: s.id, kind: "issue", title });
      const done = await create("Already done");
      const child = await c.create({ parent: done.id, kind: "issue", title: "Child", state: "done" });
      await c.update(done.id, { state: "done" });
      await policy(s.id, required);
      const item = await create("Cancel");
      const duplicate = await create("Duplicate");
      await c.relate(duplicate.id, "duplicate", item.id);
      expect((await c.get(duplicate.id)).state_category).toBe("canceled");
      await c.update(item.id, { state: "canceled" });
      expect((await c.update(item.id, { archived: true })).archived_at).toBeString();
      expect(await c.update(item.id, { archived: false })).toMatchObject({ archived_at: null, state_category: "canceled" });
      await c.update(item.id, { state: "todo" });
      await gated(c.update(item.id, { state: "done" }));
      await gated(c.update(item.id, { archived: true }), "close_first");
      await gated(c.create({ space: s.id, kind: "issue", title: "Hidden", archived: true }), "close_first");
      await c.update(done.id, { priority: 2 });
      await gated(c.update(done.id, { title: "Changed" }), "reopen_first");
      await gated(c.update(done.id, { body: "Added" }), "reopen_first");
      await gated(c.link(done.id, "https://example.invalid/new"), "reopen_first");
      await gated(c.create({ parent: done.id, kind: "issue", title: "New" }), "reopen_first");
      await gated(c.update(child.id, { state: "todo" }), "reopen_first");
      await c.update(done.id, { state: "todo" });
      await c.update(done.id, { body: "Added" });
      await gated(c.update(done.id, { state: "done" }));
    });

    single("S11 batch references roll back at the failing op and mirror ownership grants no bypass", async () => {
      const s = await space(required, { mirrors: { tracker: { enabled: true, direction: "both", owns: { state: "external" } } } });
      const item = await c.create({ space: s.id, kind: "issue", title: "Original" });
      const before = await c.events(s.id);
      await refused(
        c.batch([
          { method: "obj_update", params: { item: item.id, set: { title: "Revised" } } },
          { method: "obj_put", params: { type: "comment", item: "$0", body: "Ready" } },
          { method: "obj_update", params: { item: "$0.id", set: { state: "done" } } },
        ]),
        "scope_refused",
        { op: 2, reason: "review_required" },
      );
      expect(await c.get(item.id)).toMatchObject({ title: item.title, version: item.version, comments_count: 0 });
      expect((await c.records("comment", { item: item.id })).records).toEqual([]);
      expect(await c.events(s.id)).toEqual(before);
      const external = { tracker: { id: "7", synced_version: "v1" } };
      const synced = await c.update(item.id, { external });
      await gated(c.update(item.id, { state: "done" }, { if_version: synced.version }));
      await refused(c.update(item.id, { state: "done", external: { tracker: { id: "7", synced_version: "v2" } } }), "invalid_params");
      expect(await c.get(item.id)).toMatchObject({ external, version: synced.version, state: "backlog" });
    });

    single("S12 material matches both vectors, exact stored text, ordered URLs and live heads only", async () => {
      const s = await space(required);
      const title = "Retry";
      const body = "Handle empty responses.";
      const { id } = await c.create({ space: s.id, kind: "issue", title, body });
      const url = "https://example.invalid/pr/8";
      const sha = "2".repeat(40);
      const first = "07bd3982ea04530f0616e4d301115877abb79836b5658f2641842fb04f21fdc3";
      const second = "91f34c94a07f6996d4d216c803679ef6220e6c9ca8dd6935f8028a4941b7475e";
      const bare = digest(title, body);
      expect(await material(id)).toBe(bare);
      const link = await c.link(id, url, { kind: "pr", meta: { sha: "1".repeat(40) } });
      expect(await material(id)).toBe(first);
      await c.link(id, url, { kind: "pr", meta: { sha } });
      expect(await material(id)).toBe(second);
      await c.link(id, url, { kind: "pr", title: "Updated", meta: { sha, checks: "pass", state: "open", review: "approved" }, signal: "review" });
      expect(await material(id)).toBe(second);
      await c.put("link", { id: link.id, archived: true });
      expect(await material(id)).toBe(bare);
      await c.link(id, url, { kind: "pr", meta: { sha } });
      expect(await material(id)).toBe(second);
      await c.rm("link", link.id);
      expect(await material(id)).toBe(bare);
      const unicode = 'Re\u0301try "🧪"\\';
      const escaped = 'a\b\t\n\f\r\u001b\\"\r\né';
      await c.update(id, { title: unicode });
      expect(await material(id)).toBe(digest(unicode, body));
      await c.update(id, { body: escaped });
      expect(await material(id)).toBe(digest(unicode, escaped));
      const a = "https://example.invalid/\ue000";
      const b = "https://example.invalid/🧪";
      await c.link(id, b, { kind: "doc", meta: { sha } });
      await c.link(id, a, { kind: "pr", meta: { sha: "" } });
      const expected = digest(unicode, escaped, [
        [a, null],
        [b, null],
      ]);
      expect(await material(id)).toBe(expected);
      await c.link(id, a, { kind: "pr", meta: { sha } });
      expect(await material(id)).toBe(
        digest(unicode, escaped, [
          [a, sha],
          [b, null],
        ]),
      );
      await c.link(id, a, { kind: "doc", meta: { sha } });
      expect(await material(id)).toBe(expected);

      const project = await c.create({ space: s.id, kind: "project", title: "Release" });
      const initiative = await c.create({ space: s.id, kind: "initiative", title: "Roadmap" });
      const sibling = await c.create({ parent: project.id, kind: "issue", title: "Sibling" });
      const label = await c.put("label", { space: s.id, name: "Label" });
      const milestone = await c.put("milestone", { item: project.id, name: "Milestone" });
      const cycle = parts.includes("objectives.cycles") ? await c.put("cycle", { space: s.id, starts_on: "2099-01-01", ends_on: "2099-01-07" }) : null;
      const edits: ObjItemFields[] = [
        { title: unicode, body: escaped },
        { priority: 2 },
        { labels: [label.id] },
        { estimate: 5 },
        { due: "2099-01-03" },
        { owner: null },
        { owner: s.created_by },
        { agent: null },
        { state: "in_review" },
        { parent: project.id },
        { rank: { before: sibling.id } },
        ...(cycle ? [{ cycle: cycle.id }] : []),
        { milestone: milestone.id },
        { ext_key: "import:7" },
        { external: { tracker: { id: "8" } } },
      ];
      for (const set of edits) {
        await c.update(id, set);
        expect(await material(id), JSON.stringify(set)).toBe(expected);
      }
      await c.subscribe({ item: id }, false);
      await c.comment(id, "Discuss");
      await c.relate(id, "related", sibling.id);
      expect(await material(id)).toBe(expected);
      const prior = await material(project.id);
      await c.update(project.id, {
        start_on: "2099-01-01",
        target_on: "2099-01-03",
        members: [s.created_by],
        initiatives: [initiative.id],
        slug: "release-two",
      });
      await c.put("update", { item: project.id, health: "at_risk", body: "Delayed" });
      expect(await material(project.id)).toBe(prior);
    });

    single("S13 only direct additions and reopens advance the parent digest with review off", async () => {
      const s = await space();
      const parent = await c.create({ space: s.id, kind: "issue", title: "First" });
      const other = await c.create({ space: s.id, kind: "issue", title: "Second" });
      const check = async (first: number, second: number) => {
        for (const [item, epoch] of [
          [parent, first],
          [other, second],
        ] as const) {
          expect(await c.get(item.id, [], opt)).toMatchObject({
            version: item.version,
            updated_at: item.updated_at,
            review: { material: digest(item.title, "", [], epoch) },
          });
        }
      };
      await check(0, 0);
      const child = await c.create({ parent: parent.id, kind: "issue", title: "Child" });
      await check(1, 0);
      const grandchild = await c.create({ parent: child.id, kind: "issue", title: "Grandchild" });
      await c.update(grandchild.id, { state: "done" });
      await c.update(grandchild.id, { state: "todo" });
      await check(1, 0);
      const change = async (set: ObjItemFields, first: number, second: number) => {
        await c.update(child.id, set);
        await check(first, second);
      };
      await change({ title: "Edited" }, 1, 0);
      await change({ state: "done" }, 1, 0);
      await change({ state: "todo" }, 2, 0);
      await change({ state: "canceled" }, 2, 0);
      await change({ archived: true }, 2, 0);
      await change({ archived: false }, 3, 0);
      await change({ state: "todo" }, 4, 0);
      await change({ parent: other.id }, 4, 1);
      await change({ state: "done" }, 4, 1);
      await change({ parent: parent.id, state: "todo" }, 5, 1);
      await refused(
        c.batch([
          { method: "obj_create", params: { parent: parent.id, kind: "issue", title: "Temporary" } },
          { method: "obj_update", params: { item: "$0", set: { parent: "$0" } } },
        ]),
        "invalid_params",
        { op: 1 },
      );
      await check(5, 1);
    });
  });
  return ids;
}
