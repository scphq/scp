/**
 * The portable objectives suite (SPEC 21, appendix I): it speaks only `obj_*` methods as one human caller, so it runs against any
 * implementation.
 *
 * SCP_OBJ_TARGETS picks the targets (default `broker,broker-provider,provider`):
 * - `broker`: the TypeScript broker with its default provider, over the broker socket;
 * - `broker-provider`: the same broker configured with the HTTP provider in front of the reference provider;
 * - `provider`: the reference provider itself, as a host would call it;
 * - `url`: an HTTP server's `/v1/obj/rpc`, at SCP_OBJ_URL with the bearer in SCP_OBJ_TOKEN (a hub, or anyone's own server);
 * - `provider-url`: anyone's own provider at SCP_OBJ_PROVIDER_URL, its secret in SCP_OBJ_PROVIDER_SECRET.
 *
 * `broker` and `broker-provider` take the broker engine after a colon (`broker:rust`, `broker-provider:rust-turso`), a broker
 * target name; without one the TypeScript broker.
 */
import { afterEach, describe, expect, setDefaultTimeout, test } from "bun:test";
import { ObjectivesClient, type ObjItemView } from "@scp-dev/core";
import { ensureBuilt } from "../../../cli/src/testing/fixtures";
import { BrokerTarget } from "../broker/target";
import { BrokerWire } from "../broker/wire";
import { objProviderSecret, objProviderUrl, objTargets, objToken, objUrl } from "../environment";
import { externalCases } from "./external-cases";
import { removedCases } from "./removed-cases";
import { startReferenceProvider } from "./reference-provider";

setDefaultTimeout(30_000);
const targets = (objTargets ?? "broker,broker-provider,provider").split(",").filter(Boolean);
const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

const HUMAN = { principal: "ep_conformance_human", kind: "human", name: "human", steward: true, read_only: false };

/** the optional parts the last connected implementation serves (SPEC 21.11) */
let parts: string[] = [];

/** a client of a fresh implementation; every space it creates is new to it */
async function connect(target: string): Promise<ObjectivesClient> {
  const [kind, engine = "ts"] = target.split(":") as [string, string?];
  if (kind === "broker" || kind === "broker-provider") {
    ensureBuilt();
    const broker = new BrokerTarget(engine);
    if (kind === "broker-provider") {
      const provider = startReferenceProvider({ secret: `ref-${crypto.randomUUID()}` });
      cleanups.push(() => provider.stop());
      broker.env.SCP_OBJECTIVES_URL = provider.url;
      broker.env.SCP_OBJECTIVES_REF_SECRET = provider.secret;
      broker.env.SCP_OBJECTIVES_SECRET_ENV = "SCP_OBJECTIVES_REF_SECRET";
    }
    await broker.start();
    cleanups.push(() => broker.stop());
    const wire = await BrokerWire.connect(broker.socket);
    cleanups.push(() => wire.close());
    const hello = (await wire.hello({ human: true, tty: true })) as { capabilities: string[] };
    parts = hello.capabilities.filter((c) => c.startsWith("objectives."));
    return new ObjectivesClient((method, params) => wire.request(method, params, { unchecked: true }));
  }
  if (target === "provider" || target === "provider-url") {
    const own = target === "provider" ? startReferenceProvider({ secret: `ref-${crypto.randomUUID()}` }) : null;
    if (own) cleanups.push(() => own.stop());
    const url = own?.url ?? objProviderUrl!;
    const secret = own?.secret ?? objProviderSecret!;
    const caps = (await (await fetch(`${url}/capabilities`, { headers: { authorization: `Bearer ${secret}` } })).json()) as { capabilities?: string[] };
    parts = caps.capabilities ?? [];
    let id = 0;
    return new ObjectivesClient(async (method, params) => {
      const res = await fetch(`${url}/rpc`, {
        method: "POST",
        headers: { authorization: `Bearer ${secret}`, "content-type": "application/json", "x-scp-obj-caller": JSON.stringify(HUMAN) },
        body: JSON.stringify({ jsonrpc: "2.0", id: ++id, method, params }),
      });
      const body = (await res.json()) as { result?: unknown; error?: { message: string; data?: { code?: string } } };
      if (body.error) throw Object.assign(new Error(body.error.message), { code: body.error.data?.code });
      return body.result;
    });
  }
  if (target === "url") {
    const boot = (await (await fetch(`${objUrl}/v1/obj/bootstrap`, { headers: { authorization: `Bearer ${objToken}` } })).json()) as {
      capabilities?: string[];
    };
    parts = boot.capabilities ?? [];
    return ObjectivesClient.http({ base: objUrl!, token: objToken! });
  }
  throw new Error(`unknown objectives target ${target}`);
}

const code = async (p: Promise<unknown>): Promise<string> => {
  try {
    await p;
    return "ok";
  } catch (error) {
    return String((error as { code?: unknown }).code);
  }
};

let n = 0;
/** a space of its own on the implementation, so a shared server (the url target) runs the suite too */
async function space(client: ObjectivesClient) {
  const tag = `${Date.now().toString(36)}${(n++).toString(36)}`.slice(-8);
  const created = await client.spaceCreate({ slug: `conf-${tag}`, key: `C${tag.toUpperCase().replace(/[^A-Z0-9]/g, "")}`.slice(0, 10) });
  return created;
}

for (const target of targets) {
  describe(`portable objectives [${target}]`, () => {
    test("a space gets its key and default states, and items get short ids, addresses and a project path", async () => {
      const c = await connect(target);
      const s = await space(c);
      expect(s.states.map((st) => st.id)).toEqual(["triage", "backlog", "todo", "in_progress", "in_review", "blocked", "done", "canceled"]);
      const p = await c.create({ space: s.address, kind: "project", title: "Core work" });
      const i = await c.create({ parent: p.id, kind: "issue", title: "First" });
      expect(p.short_id).toBe(`${s.key}-1`);
      expect(i).toMatchObject({ short_id: `${s.key}-2`, parent: p.id, project: p.id, state: "backlog" });
      expect((await c.get(`${s.address}/core-work`)).id).toBe(p.id);
      expect(await code(c.get(`${s.key}-99`))).toBe("not_found");
    });

    test("external entries: ext_key is the key entry, ids are unique per space and system, writes check if_version, and mirror settings", async () => {
      const c = await connect(target);
      const s = await space(c);
      await externalCases(
        (method, params) =>
          c.call(method, params).then(
            (result) => ({ result }),
            (error: { code?: string }) => ({ code: String(error.code) }),
          ),
        s.address,
      );
    });

    for (const removed of removedCases)
      test(removed.name, async () => {
        const c = await connect(target);
        const s = await space(c);
        await removed.run(
          (method, params) =>
            c.call(method, params).then(
              (result) => ({ result }),
              (error: { code?: string }) => ({ code: String(error.code) }),
            ),
          s.address,
        );
      });

    test("a timestamp parameter needs an RFC 3339 offset", async () => {
      const c = await connect(target);
      const s = await space(c);
      await c.create({ space: s.address, kind: "issue", title: "x" });
      expect(await code(c.inboxMark({ all: true, snooze_until: "2099-01-01T00:00:00" }))).toBe("invalid_params");
      expect(await code(c.items({ space: s.address, filter: { field: "created_at", op: "gt", value: "2000-01-01T00:00:00" } }))).toBe("invalid_params");
      expect((await c.items({ space: s.address, filter: { field: "created_at", op: "gt", value: "2000-01-01T01:00:00+01:00" } })).items.length).toBe(1);
    });

    test("a string holding U+0000 or an unpaired surrogate is refused", async () => {
      const c = await connect(target);
      const s = await space(c);
      for (const title of ["a\u0000b", "a\ud800b", "a\udc00"]) expect(await code(c.create({ space: s.address, kind: "issue", title }))).toBe("invalid_params");
      expect(await code(c.items({ space: s.address, filter: "title:x\u0000" }))).toBe("invalid_params");
      expect((await c.create({ space: s.address, kind: "issue", title: "ok \ud83d\ude00" })).title).toBe("ok \ud83d\ude00");
    });

    test("rollups weigh descendant issues by estimate and follow moves", async () => {
      const c = await connect(target);
      const s = await space(c);
      const top = await c.create({ space: s.address, kind: "project", title: "top" });
      const sub = await c.create({ parent: top.id, kind: "project", title: "sub" });
      const a = await c.create({ parent: sub.id, kind: "issue", title: "a", estimate: 3 });
      await c.create({ parent: sub.id, kind: "issue", title: "b", state: "canceled" });
      await c.update(a.id, { state: "done" });
      expect((await c.get(top.id)).rollup).toMatchObject({ issues: 2, completed: 1, canceled: 1, progress: 1 });
      await c.update(a.id, { parent: null });
      expect((await c.get(top.id)).rollup).toMatchObject({ issues: 1, completed: 0 });
      expect(await code(c.update(top.id, { parent: sub.id }))).toBe("invalid_params");
    });

    test("filters in both grammars, search and a stable cursor", async () => {
      const c = await connect(target);
      const s = await space(c);
      await c.put("label", { space: s.address, name: "bug" });
      for (let k = 0; k < 9; k++)
        await c.create({
          space: s.address,
          kind: "issue",
          title: k === 4 ? "rate limit on publish" : `task ${k}`,
          priority: k % 5,
          labels: k % 3 ? [] : ["bug"],
        });
      expect((await c.items({ space: s.address, filter: "label:bug" })).items.length).toBe(3);
      expect((await c.items({ space: s.address, filter: { field: "priority", op: "lte", value: "high" }, count: true })).total).toBe(4);
      expect((await c.items({ space: s.address, q: "rate lim" })).items.map((i) => i.title)).toEqual(["rate limit on publish"]);
      const seen = new Set<string>();
      let cursor: string | null = null;
      do {
        const page: { items: ObjItemView[]; cursor: string | null } = await c.items({
          space: s.address,
          limit: 4,
          sort: [{ field: "priority", dir: "desc" }],
          cursor,
        });
        for (const i of page.items) seen.add(i.id);
        cursor = page.cursor;
      } while (cursor);
      expect(seen.size).toBe(9);
      expect(await code(c.items({ space: s.address, filter: { field: "nope", op: "eq", value: 1 } }))).toBe("invalid_params");
    });

    test("relations, comments, links and status updates, with blocked, duplicate and health", async () => {
      const c = await connect(target);
      const s = await space(c);
      const a = await c.create({ space: s.address, kind: "issue", title: "a" });
      const b = await c.create({ space: s.address, kind: "issue", title: "b" });
      const d = await c.create({ space: s.address, kind: "issue", title: "d" });
      expect(await c.relate(a.id, "blocked_by", b.id)).toMatchObject({ relation: "blocks", from: b.id, to: a.id });
      expect((await c.get(a.id)).blocked).toBe(true);
      await c.relate(d.id, "duplicate", a.id);
      expect((await c.get(d.id)).state).toBe("canceled");
      expect(await c.comment(a.id, "a note")).toMatchObject({ kind: "comment", body: "a note" });
      const link = await c.link(a.id, "https://example.com/pr/1", { kind: "pr", meta: { checks: "fail" } });
      expect(await code(c.link(a.id, "https://example.com/doc/1", { kind: "doc", signal: "review" }))).toBe("invalid_params");
      await c.rm("link", link.id);
      expect((await c.get(a.id)).links_count).toBe(0);
      const p = await c.create({ space: s.address, kind: "project", title: "p" });
      await c.put("update", { item: p.id, health: "at_risk", body: "slow" });
      expect((await c.get(p.id)).health).toBe("at_risk");
    });

    test("events number every change, batches are atomic, client ids are idempotent and versions conflict", async () => {
      const c = await connect(target);
      const s = await space(c);
      const key = `k-${crypto.randomUUID()}`;
      const a = await c.create({ space: s.address, kind: "issue", title: "a", client_id: key });
      expect((await c.create({ space: s.address, kind: "issue", title: "a", client_id: key })).id).toBe(a.id);
      expect(await code(c.update(a.id, { title: "b" }, { if_version: a.version + 3 }))).toBe("conflict");
      const ok = await c.batch([
        { method: "obj_create", params: { space: s.address, kind: "project", title: "p" } },
        { method: "obj_create", params: { parent: "$0", kind: "issue", title: "c" } },
      ]);
      expect((ok.results[1] as ObjItemView).parent).toBe((ok.results[0] as ObjItemView).id);
      expect(
        await code(
          c.batch([
            { method: "obj_create", params: { space: s.address, kind: "issue", title: "gone" } },
            { method: "obj_create", params: { space: s.address, kind: "epic", title: "x" } },
          ]),
        ),
      ).toBe("invalid_params");
      expect((await c.items({ space: s.address, count: true })).total).toBe(3);
      const events = (await c.events(s.address)).events;
      expect(events.map((e) => e.seq)).toEqual(events.map((_, i) => events[0]!.seq + i));
      expect(events.some((e) => e.type === "created")).toBe(true);
    });

    test("saved views, the my view and the decision queue", async () => {
      const c = await connect(target);
      if (!parts.includes("objectives.views")) return;
      const s = await space(c);
      const a = await c.create({ space: s.address, kind: "issue", title: "mine", state: "in_review" });
      await c.create({ space: s.address, kind: "issue", title: "other", state: "done" });
      const v = await c.put("view", { space: s.address, name: "review", filter: "state:in_review" });
      expect((await c.items({ view: v.id })).items.map((i) => i.id)).toEqual([a.id]);
      expect((await c.items({ space: s.address, view: "my" })).items.map((i) => i.id)).toEqual([a.id]);
      expect((await c.items({ space: s.address, view: "decisions" })).items).toEqual([expect.objectContaining({ id: a.id, decision_reason: "review" })]);
    });
  });
}
