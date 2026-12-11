/**
 * `obj_records {removed: true}` (SPEC 21.3, 21.12), as one space admin sees it. Shared by the portable suite, the broker
 * suite and the hub suite, so every engine, store and host answers the same.
 */
import { expect } from "bun:test";

/** one `obj_*` call: its result, or its refusal's code; `invalid` marks params a wire schema refuses, sent on purpose */
export type RemovedCall = (method: string, params: Record<string, unknown>, invalid?: boolean) => Promise<{ result?: unknown; code?: string }>;

// biome-ignore lint/suspicious/noExplicitAny: answers are read loosely in conformance cases
type Any = any;

const TIME = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/;

function caller(call: RemovedCall) {
  const ok = async (method: string, params: Record<string, unknown>): Promise<Any> => {
    const r = await call(method, params);
    if (r.code !== undefined) throw new Error(`${method} ${JSON.stringify(params)} refused ${r.code}`);
    return r.result;
  };
  const refusal = async (params: Record<string, unknown>) => (await call("obj_records", params, true)).code ?? "ok";
  const list = (type: string, item: string, page: Record<string, unknown> = {}): Promise<Any> => ok("obj_records", { type, item, ...page });
  const issue = (space: string, title: string): Promise<Any> => ok("obj_create", { space, kind: "issue", title });
  return { ok, refusal, list, issue };
}

const ids = (records: Any[]): string[] => records.map((r) => r.id);
const byId = (records: Any[], id: string): Any => records.find((r) => r.id === id);

async function links(call: RemovedCall, space: string): Promise<void> {
  const { ok, list, issue } = caller(call);
  const a = await issue(space, "links");
  const made: Any[] = [];
  for (const n of [1, 2, 3])
    made.push(
      await ok("obj_put", { type: "link", item: a.id, url: `https://tracker.test/att/${n}`, ...(n === 2 ? { external: { tracker: { id: "ATT-2" } } } : {}) }),
    );
  const [first, gone, last] = made;
  expect(await ok("obj_rm", { type: "link", id: gone.id })).toEqual({ removed: true });

  const plain = await list("link", a.id);
  expect(ids(plain.records).sort()).toEqual([first.id, last.id].sort());
  expect(Object.keys(plain).sort()).toEqual(["cursor", "principals", "records"]);
  expect(plain.records.some((r: Any) => "removed_at" in r)).toBe(false);

  const all = await list("link", a.id, { removed: true });
  expect(all.removed).toBe(true);
  expect(ids(all.records).sort()).toEqual([first.id, gone.id, last.id].sort());
  const listed = byId(all.records, gone.id);
  expect(listed).toEqual({ ...gone, removed_at: expect.stringMatching(TIME) });
  expect(listed.external).toEqual({ tracker: { id: "ATT-2" } });
  expect(listed.removed_at >= gone.created_at).toBe(true);
  expect(all.records.filter((r: Any) => r.id !== gone.id)).toEqual(plain.records);

  const paged: Any[] = [];
  let cursor: string | null = null;
  do {
    const page: Any = await list("link", a.id, { removed: true, limit: 1, ...(cursor ? { cursor } : {}) });
    expect(page.records).toHaveLength(1);
    expect(page.removed).toBe(true);
    paged.push(page.records[0]);
    cursor = page.cursor;
  } while (cursor);
  expect(paged).toEqual(all.records);
  const two = await list("link", a.id, { removed: true, limit: 2 });
  expect(two.records).toEqual(all.records.slice(0, 2));
  expect((await list("link", a.id, { removed: true, limit: 2, cursor: two.cursor })).records).toEqual(all.records.slice(2));

  await ok("obj_put", { type: "link", id: gone.id, external: { tracker: { id: "ATT-9", synced_version: "4" } } });
  const after = byId((await list("link", a.id, { removed: true })).records, gone.id);
  expect(after).toEqual({ ...listed, external: { tracker: { id: "ATT-9", synced_version: "4" } } });
  expect((await list("link", a.id)).records).toEqual(plain.records);

  expect((await ok("obj_put", { type: "link", item: a.id, url: gone.url })).id).toBe(gone.id);
  const restored = byId((await list("link", a.id, { removed: true })).records, gone.id);
  expect("removed_at" in restored).toBe(false);
  expect(ids((await list("link", a.id)).records).sort()).toEqual([first.id, gone.id, last.id].sort());
}

async function relations(call: RemovedCall, space: string): Promise<void> {
  const { ok, list, issue } = caller(call);
  const a = await issue(space, "from");
  const b = await issue(space, "to");
  const c = await issue(space, "kept");
  const blocks = await ok("obj_put", { type: "relation", item: a.id, relation: "blocks", to: b.id, external: { tracker: { id: "REL-1" } } });
  const related = await ok("obj_put", { type: "relation", item: a.id, relation: "related", to: c.id });
  expect(await ok("obj_rm", { type: "relation", id: blocks.id })).toEqual({ removed: true });

  expect((await list("relation", a.id)).records).toEqual([related]);
  const plainB = await list("relation", b.id);
  expect(plainB.records).toEqual([]);
  expect("removed" in plainB).toBe(false);

  const fromA = await list("relation", a.id, { removed: true });
  expect(fromA.removed).toBe(true);
  expect(ids(fromA.records).sort()).toEqual([blocks.id, related.id].sort());
  const listed = byId(fromA.records, blocks.id);
  expect(listed).toEqual({ ...blocks, removed_at: expect.stringMatching(TIME) });
  expect(listed.removed_at >= blocks.created_at).toBe(true);
  expect(byId(fromA.records, related.id)).toEqual(related);

  const fromB = await list("relation", b.id, { removed: true });
  expect(fromB.removed).toBe(true);
  expect(fromB.records).toEqual([{ ...listed, relation: "blocked_by" }]);

  await ok("obj_put", { type: "relation", id: blocks.id, external: { tracker: { id: "REL-2" } } });
  expect((await list("relation", b.id, { removed: true })).records).toEqual([{ ...listed, relation: "blocked_by", external: { tracker: { id: "REL-2" } } }]);
  expect(byId((await list("relation", a.id, { removed: true })).records, blocks.id)).toEqual({ ...listed, external: { tracker: { id: "REL-2" } } });
  expect((await list("relation", a.id)).records).toEqual([related]);
}

async function refusals(call: RemovedCall, space: string): Promise<void> {
  const { refusal, list, issue } = caller(call);
  const a = await issue(space, "refusals");
  for (const type of ["link", "relation"]) {
    for (const removed of [false, null, 1, "true"]) expect(await refusal({ type, item: a.id, removed }), `${type} ${removed}`).toBe("invalid_params");
    const empty = await list(type, a.id, { removed: true });
    expect(empty).toEqual({ records: [], cursor: null, principals: {}, removed: true });
  }
  for (const type of ["comment", "milestone", "update"]) expect(await refusal({ type, item: a.id, removed: true }), type).toBe("invalid_params");
  for (const type of ["state", "label", "cycle", "view", "template"]) expect(await refusal({ type, space, removed: true }), type).toBe("invalid_params");
}

/** each case runs in a space of its own or a shared one: none depends on another */
export const removedCases: { name: string; run: (call: RemovedCall, space: string) => Promise<void> }[] = [
  { name: "obj_records removed: true adds an item's removed links with removed_at and their entries, and pages across live and removed", run: links },
  { name: "obj_records removed: true lists a removed relation from either end with its entry", run: relations },
  { name: "obj_records answers removed: true beside an empty listing, and refuses removed for another value or type", run: refusals },
];
