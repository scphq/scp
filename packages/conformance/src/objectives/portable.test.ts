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
import { newId, type ObjectivesClient, type ObjItemView, type ObjRecord } from "@scp-dev/core";
import { externalCases } from "./external-cases";
import { removedCases } from "./removed-cases";
import { type Connection, connectTarget, HUMAN, targets } from "./targets";

setDefaultTimeout(30_000);
let connection: Connection | undefined;
afterEach(async () => {
  await connection?.close();
});

async function connect(target: string) {
  connection = await connectTarget(target);
  return connection.client;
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
    if (target === "provider" || target === "provider-url") {
      async function providerAsk() {
        let now = Date.now();
        connection = await connectTarget(target, false, () => now);
        if (!connection.parts.includes("objectives.ask")) return;
        const { client: c, db } = connection;
        const provider = connection.host!();
        const system = { ...HUMAN, principal: "system", name: "host" };
        const agent = newId("ep");
        await provider.syncPrincipals([
          { id: HUMAN.principal, kind: HUMAN.kind, name: HUMAN.name, address: "local/", steward: true },
          { id: agent, kind: "agent", name: "worker", address: "local/worker", steward: false },
        ]);
        const s = await space(c);
        await c.spaceMember({ space: s.address, principal: agent, role: "member" });
        const { id: item } = await c.create({ space: s.address, kind: "issue", title: "work", agent });
        const { ask } = await c.ask(item, "ready?");
        const message = newId("msg");
        const report = { comment: ask.id, message, to: agent };
        const sent = () => provider.call(system, "obj_ask_sent", report);
        const held = () => provider.call(system, "obj_ask_sent", { comment: ask.id, error: "held" });
        const answer = (from: string, body: string) => provider.call(system, "obj_answered", { message, from, body });
        const comments = async (kind: string) => {
          const records: ObjRecord[] = [];
          let cursor: string | null = null;
          do {
            const page = await c.records("comment", { item }, { cursor });
            records.push(...page.records.filter((r) => r.kind === kind));
            cursor = page.cursor;
          } while (cursor);
          return records;
        };
        const answers = () => comments("answer");
        const askError = async () => {
          const [current] = await comments("ask");
          expect(current?.id).toBe(ask.id);
          return current?.error;
        };
        const expectLinkedAnswer = async () => {
          await answer(agent, "yes");
          const replies = await answers();
          expect(replies).toHaveLength(1);
          expect(replies[0]).toMatchObject({ reply_to: ask.id, author: agent, body: "yes" });
          return replies;
        };

        // The binding exposes answers but no registration deadline.
        const registrations = () => db?.query("SELECT * FROM obj_asks").all();
        const expectRegistrationKept = async (later: () => Promise<unknown>) => {
          await sent();
          const original = registrations();
          if (target === "provider") expect(original).toMatchObject([{ message, comment: ask.id, target: agent, expires_at: now + 7 * 86_400_000 }]);
          now += 86_400_000;
          await later();
          if (target === "provider") expect(registrations()).toEqual(original);
        };
        return { agent, sent, held, answer, answers, askError, expectLinkedAnswer, registrations, expectRegistrationKept };
      }

      test("replaying obj_ask_sent keeps the mapping and deadline and never reopens an answered ask", async () => {
        const fixture = await providerAsk();
        if (!fixture) return;
        await fixture.expectRegistrationKept(fixture.sent);
        await fixture.answer(HUMAN.principal, "wrong target");
        expect(await fixture.answers()).toEqual([]);
        const first = await fixture.expectLinkedAnswer();
        await fixture.sent();
        if (target === "provider") expect(fixture.registrations()).toEqual([]);
        await fixture.answer(fixture.agent, "second");
        expect(await fixture.answers()).toEqual(first);
      });

      test("obj_ask_sent ignores a held report after registration", async () => {
        const fixture = await providerAsk();
        if (!fixture) return;
        await fixture.expectRegistrationKept(fixture.held);
        const error = await fixture.askError();
        await fixture.expectLinkedAnswer();
        expect(error).toBeFalsy();
      });

      test("obj_ask_sent registers a released ask after a held report", async () => {
        const fixture = await providerAsk();
        if (!fixture) return;
        await fixture.held();
        if (target === "provider") expect(await fixture.askError()).toBe("held");
        await fixture.sent();
        if (target === "provider") expect(await fixture.askError()).toBeFalsy();
        await fixture.expectLinkedAnswer();
      });
    }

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
      if (!connection!.parts.includes("objectives.views")) return;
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
