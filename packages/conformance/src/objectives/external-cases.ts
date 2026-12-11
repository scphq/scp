/**
 * External entries and mirror settings (SPEC 21.12), as one space admin sees them. Shared by the portable suite, the broker
 * suite and the hub suite, so every engine and store answers the same.
 */
import { expect } from "bun:test";

/** one `obj_*` call: its result, or its refusal's code */
export type ObjCall = (method: string, params: Record<string, unknown>) => Promise<{ result?: unknown; code?: string }>;

// biome-ignore lint/suspicious/noExplicitAny: answers are read loosely in conformance cases
type Any = any;

export async function externalCases(call: ObjCall, space: string): Promise<void> {
  const ok = async (method: string, params: Record<string, unknown>): Promise<Any> => {
    const r = await call(method, params);
    if (r.code !== undefined) throw new Error(`${method} ${JSON.stringify(params)} refused ${r.code}`);
    return r.result;
  };
  const code = async (method: string, params: Record<string, unknown>) => (await call(method, params)).code ?? "ok";

  const a = await ok("obj_create", {
    space,
    kind: "issue",
    title: "a",
    ext_key: "imp:1",
    external: { tracker: { id: "L-1", url: "https://tracker.test/L-1", synced_at: "2026-12-09T13:00:00+01:00" } },
  });
  expect(a.external).toEqual({ key: { id: "imp:1" }, tracker: { id: "L-1", url: "https://tracker.test/L-1", synced_at: "2026-12-09T12:00:00.000Z" } });
  expect(Object.keys(a.external)).toEqual(["key", "tracker"]);
  expect(await code("obj_create", { space, kind: "issue", title: "b", external: { tracker: { id: "L-1" } } })).toBe("invalid_params");
  expect(await code("obj_create", { space, kind: "issue", title: "b", external: { key: { id: "imp:1" } } })).toBe("invalid_params");
  expect(await code("obj_create", { space, kind: "issue", title: "b", external: { "Not-A-System": { id: "1" } } })).toBe("invalid_params");
  for (const url of ["https://", "http:///x", "https://host:99999/", "https://ho st/", "https://[zz]/"])
    expect(await code("obj_create", { space, kind: "issue", title: "u", external: { web: { id: "U-1", url } } }), url).toBe("invalid_params");
  const b = await ok("obj_create", { space, kind: "issue", title: "b", external: { key: { id: "imp:2" } } });
  expect(b.ext_key).toBe("imp:2");

  expect(await code("obj_update", { item: a.id, set: { external: { tracker: { id: "L-1", synced_version: "3" } } }, if_version: a.version + 1 })).toBe(
    "conflict",
  );
  const a2 = await ok("obj_update", { item: a.id, set: { external: { tracker: { id: "L-1", synced_version: "3" } } }, if_version: a.version });
  expect(a2.version).toBe(a.version + 1);
  expect(a2.external.tracker).toEqual({ id: "L-1", synced_version: "3" });
  expect((await ok("obj_update", { item: a.id, set: { external: { tracker: { id: "L-1", synced_version: "3" } } } })).version).toBe(a2.version);
  const events = (await ok("obj_events", { space, item: a.id })).events as Any[];
  expect(events.at(-1)).toMatchObject({
    type: "external",
    item: a.id,
    changes: {
      external: {
        from: { tracker: { id: "L-1", url: "https://tracker.test/L-1", synced_at: "2026-12-09T12:00:00.000Z" } },
        to: { tracker: { id: "L-1", synced_version: "3" } },
      },
    },
  });

  const ids = async (filter: unknown) => ((await ok("obj_items", { space, filter, sort: [{ field: "number", dir: "asc" }] })).items as Any[]).map((i) => i.id);
  expect(await ids("ext:tracker:L-1")).toEqual([a.id]);
  expect(await ids("ext:imp:2")).toEqual([b.id]);
  expect(await ids({ field: "external", op: "has", value: "tracker" })).toEqual([a.id]);
  expect(await ids({ field: "external", op: "eq", value: "key:imp:2" })).toEqual([b.id]);
  expect(await ids("-ext:tracker:L-1")).toEqual([b.id]);
  const many = ["tracker:L-1", ...Array.from({ length: 499 }, (_, n) => `tracker:none-${n}`)];
  expect(await ids({ field: "external", op: "in", value: many })).toEqual([a.id]);
  expect(await ids({ field: "external", op: "nin", value: many })).toEqual([b.id]);
  const zeros = await ok("obj_create", { space, kind: "issue", title: "zeros", ext_key: "0007" });
  const seven = await ok("obj_create", { space, kind: "issue", title: "seven", ext_key: "7" });
  expect(await ids("ext:0007")).toEqual([zeros.id]);
  expect(await ids("ext:0007,tracker:missing")).toEqual([zeros.id]);
  expect(await ids("ext:7")).toEqual([seven.id]);
  const long = "x".repeat(256);
  const far = await ok("obj_create", { space, kind: "issue", title: "far", external: { desk: { id: long } } });
  expect(await ids(`ext:desk:${long}`)).toEqual([far.id]);

  const c = await ok("obj_put", { type: "comment", item: a.id, body: "synced", external: { tracker: { id: "C-1" } } });
  expect(c.external).toEqual({ tracker: { id: "C-1" } });
  expect(await code("obj_put", { type: "label", space, name: "dup", external: { tracker: { id: "L-1" } } })).toBe("ok");
  expect(await code("obj_put", { type: "label", space, name: "dup2", external: { tracker: { id: "L-1" } } })).toBe("invalid_params");
  const c2 = await ok("obj_put", { type: "comment", id: c.id, external: { tracker: null, desk: { id: "J-9" } } });
  expect(c2).toMatchObject({ id: c.id, body: "synced", external: { desk: { id: "J-9" } } });
  expect(((await ok("obj_records", { type: "comment", item: a.id })).records as Any[])[0].external).toEqual({ desk: { id: "J-9" } });
  expect(await code("obj_put", { type: "view", space, name: "v", external: { tracker: { id: "V" } } })).toBe("invalid_params");
  const last = ((await ok("obj_events", { space, item: a.id })).events as Any[]).at(-1);
  expect(last).toMatchObject({
    type: "external",
    record: { type: "comment", id: c.id },
    changes: { external: { from: { tracker: { id: "C-1" } }, to: { desk: { id: "J-9" } } } },
  });

  const mirrors = { tracker: { enabled: true, direction: "both", owns: { title: "external", state: "scp" } }, gh: { enabled: false, direction: "in" } };
  const updated = await ok("obj_space_update", { space, set: { settings: { mirrors } } });
  expect(updated.settings.mirrors).toEqual(mirrors);
  expect(Object.keys(updated.settings.mirrors)).toEqual(["gh", "tracker"]);
  expect(await code("obj_space_update", { space, set: { settings: { mirrors: { tracker: { enabled: true, direction: "sideways" } } } } })).toBe(
    "invalid_params",
  );
  expect(
    await code("obj_space_update", { space, set: { settings: { mirrors: { tracker: { enabled: true, direction: "in", owns: { nope: "scp" } } } } } }),
  ).toBe("invalid_params");
}
