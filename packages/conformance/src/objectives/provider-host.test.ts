/** a broker in front of an external objectives provider (SPEC Appendix I): principals, messages, asks and answers cross the binding */
import { Database } from "bun:sqlite";
import { type Broker, startBroker } from "@scp-dev/broker";
import { HttpObjectivesProvider } from "@scp-dev/core";
import { join } from "node:path";
import { afterEach, expect, setDefaultTimeout, test } from "bun:test";
import { ensureBuilt } from "../../../cli/src/testing/fixtures";
import { BrokerFixture } from "../broker/suite";
import { BrokerTarget } from "../broker/target";
import { refusal } from "../broker/wire";
import { objBrokers } from "../environment";
import { waitFor } from "../targets";
import { startReferenceProvider } from "./reference-provider";

setDefaultTimeout(60_000);
const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

type Message = { id: string; kind: string; obj?: { type: string }; body: { text: string } };

/** the broker engines this runs against, broker target names: SCP_OBJ_BROKERS (default `ts`) */
const engines = (objBrokers ?? "ts").split(",").filter(Boolean);
const providerOpsEngines = engines.filter((engine) => engine === "ts");

/** a broker of `engine` in front of a fresh reference provider, with the human and an issue in `local/scp` assigned to the agent `holder` */
async function held(engine: string) {
  ensureBuilt();
  const provider = startReferenceProvider({ secret: `ref-${crypto.randomUUID()}` });
  cleanups.push(() => provider.stop());
  const target = new BrokerTarget(engine);
  target.env.SCP_OBJECTIVES_URL = provider.url;
  target.env.SCP_OBJECTIVES_REF_SECRET = provider.secret;
  target.env.SCP_OBJECTIVES_SECRET_ENV = "SCP_OBJECTIVES_REF_SECRET";
  await target.start();
  const broker = new BrokerFixture(target);
  cleanups.push(async () => {
    await broker.closeWires();
    await target.dispose();
  });
  const human = await broker.human();
  const holder = await broker.agent("holder", "codex");
  await human.request("obj_space_create", { slug: "scp", key: "SCP" });
  await human.request("obj_space_member", { space: "local/scp", principal: "local/holder", role: "member" });
  const issue = await human.request<{ id: string }>("obj_create", { space: "local/scp", kind: "issue", title: "held", agent: "local/holder" });
  const agent = async () => (await (await broker.human()).request<{ agent: string | null }>("obj_get", { item: issue.id })).agent;
  return { target, broker, human, holder, issue, agent };
}

for (const engine of engines)
  test(`an external provider learns the broker's agents, its messages reach them once, and an ask's reply comes back as the answer [${engine}]`, async () => {
    ensureBuilt();
    const provider = startReferenceProvider({ secret: `ref-${crypto.randomUUID()}` });
    cleanups.push(() => provider.stop());
    const target = new BrokerTarget(engine);
    target.env.SCP_OBJECTIVES_URL = provider.url;
    target.env.SCP_OBJECTIVES_REF_SECRET = provider.secret;
    target.env.SCP_OBJECTIVES_SECRET_ENV = "SCP_OBJECTIVES_REF_SECRET";
    await target.start();
    const broker = new BrokerFixture(target);
    cleanups.push(async () => {
      await broker.closeWires();
      await target.dispose();
    });
    const human = await broker.human();
    expect(human.hello.capabilities).toEqual(expect.arrayContaining(["objectives", "objectives.ask", "objectives.views"]));
    const lead = await broker.agent("lead", "codex");
    await human.request("obj_space_create", { slug: "scp", key: "SCP" });
    await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member" });
    const issue = await human.request<{ id: string }>("obj_create", { space: "local/scp", kind: "issue", title: "decide", agent: "local/lead" });
    const seen = new Map<string, Message>();
    const inbox = async () => {
      for (const m of (await lead.request<{ messages: Message[] }>("inbox")).messages) seen.set(m.id, m);
      return [...seen.values()];
    };
    await waitFor(async () => (await inbox()).some((m) => m.obj?.type === "assigned"), "the assigned message");
    const asked = await human.request<{ message: string; pending: boolean }>("obj_ask", { item: issue.id, text: "A or B?" });
    expect(asked.pending).toBe(true);
    await waitFor(async () => (await inbox()).some((m) => m.id === asked.message), "the ask");
    expect((await inbox()).filter((m) => m.obj?.type === "assigned").length).toBe(1);
    await lead.request("send", { to: "local/", reply_to: asked.message, body: "B", kind: "reply" });
    await waitFor(
      async () =>
        (await human.request<{ last_update: { kind: string; text: string } | null }>("obj_context", { item: issue.id })).last_update?.kind === "answer",
      "the answer",
    );
  });

for (const engine of engines)
  test(`a provider wait syncs this machine's changed principals before each poll and fails unavailable while the provider cannot take them [${engine}]`, async () => {
    ensureBuilt();
    const provider = startReferenceProvider({ secret: `ref-${crypto.randomUUID()}` });
    cleanups.push(() => provider.stop());
    const target = new BrokerTarget(engine);
    target.env.SCP_OBJECTIVES_URL = provider.url;
    target.env.SCP_OBJECTIVES_REF_SECRET = provider.secret;
    target.env.SCP_OBJECTIVES_SECRET_ENV = "SCP_OBJECTIVES_REF_SECRET";
    await target.start();
    const broker = new BrokerFixture(target);
    cleanups.push(async () => {
      await broker.closeWires();
      await target.dispose();
    });
    const human = await broker.human();
    await broker.agent("lead", "codex");
    await human.request("obj_space_create", { slug: "scp", key: "SCP" });
    await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member" });
    const issue = await human.request<{ id: string }>("obj_create", { space: "local/scp", kind: "issue", title: "decide", agent: "local/lead" });
    const waiting = refusal(human.request("obj_ask", { item: issue.id, text: "A or B?", wait_s: 10 }));
    await Bun.sleep(300);
    provider.failPrincipals = true;
    await broker.agent("newcomer", "codex");
    expect(await waiting).toBe("unavailable");
  });

for (const engine of engines)
  test(`a kind-only spawn grant at a provider creates the worker's item under the granter's own objective [${engine}]`, async () => {
    ensureBuilt();
    const provider = startReferenceProvider({ secret: `ref-${crypto.randomUUID()}` });
    cleanups.push(() => provider.stop());
    const target = new BrokerTarget(engine);
    target.env.SCP_OBJECTIVES_URL = provider.url;
    target.env.SCP_OBJECTIVES_REF_SECRET = provider.secret;
    target.env.SCP_OBJECTIVES_SECRET_ENV = "SCP_OBJECTIVES_REF_SECRET";
    await target.start();
    const broker = new BrokerFixture(target);
    cleanups.push(async () => {
      await broker.closeWires();
      await target.dispose();
    });
    const key = (pid: number) => `pid:${pid}:Thu-Oct-15-10:00:00-2026`;
    const placed = (handle: string, pid: number, parents: number[] = [], extra: Record<string, unknown> = {}) =>
      broker.agent(handle, "codex", {}, { process: key(pid), lineage: [pid, ...parents].map(key), ...extra });
    const human = await broker.human();
    const lead = await placed("lead", 100);
    await human.request("obj_space_create", { slug: "scp", key: "SCP" });
    await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member", tree: true });
    const lane = await human.request<{ id: string; short_id: string }>("obj_create", {
      space: "local/scp",
      kind: "project",
      title: "lane",
      agent: "local/lead",
    });
    const objective = async (handle: string) =>
      (await human.request<{ endpoints: { address: string; objective?: { item: string } }[] }>("list", { all: true })).endpoints.find(
        (e) => e.address === `local/${handle}`,
      )?.objective;
    const first = await lead.request<{ token: string }>("grant", { name: "w1", objective: { item: lane.short_id } });
    const w1 = await placed("w1", 200, [100], { grant: first.token });
    await waitFor(async () => (await objective("w1"))?.item === lane.id, "w1's objective");
    const second = await w1.request<{ token: string }>("grant", { name: "w2", objective: { kind: "issue" } });
    const w2 = await placed("w2", 300, [200, 100], { grant: second.token });
    const made = await waitFor(async () => {
      const { items } = await human.request<{ items: { title: string; parent: string | null; agent: string | null }[] }>("obj_items", {
        space: "local/scp",
      });
      return items.find((i) => i.title === "w2");
    }, "w2's issue");
    expect(made).toMatchObject({ parent: lane.id, agent: w2.id });
  });

for (const engine of engines)
  test(`a claim refused after it met a stale holder of its handle releases nothing at the provider [${engine}]`, async () => {
    const { target, broker, holder, agent } = await held(engine);
    const kid = await broker.agent("kid", "codex");
    const boss = await broker.agent("boss", "codex");
    const { token } = await boss.request<{ token: string }>("grant", { name: "holder", ttl_s: 1 });
    await broker.closeWires();
    await target.stop();
    const db = new Database(join(target.dir, "relay.db"));
    db.query("UPDATE endpoints SET last_seen = 1, created_at = 1 WHERE id = ?").run(holder.id);
    db.query("UPDATE endpoints SET parent_ep = ? WHERE id = ?").run(holder.id, kid.id);
    db.close();
    await target.start();
    await Bun.sleep(1200);
    expect(await refusal(broker.agent("holder", "claude-code", {}, { grant: token }))).toBeDefined();
    await Bun.sleep(500);
    expect(await agent()).toBe(holder.id);
  });

for (const engine of engines)
  test(`an agent the sweep deletes past the handle bound has its items released at the provider [${engine}]`, async () => {
    const { target, broker, holder, agent } = await held(engine);
    await broker.closeWires();
    await target.stop();
    const db = new Database(join(target.dir, "relay.db"));
    db.query("UPDATE endpoints SET last_seen = 1, created_at = 1 WHERE id = ?").run(holder.id);
    db.query("UPDATE deliveries SET expires_at = 1 WHERE endpoint = ?").run(holder.id);
    db.close();
    await target.start();
    await waitFor(async () => (await agent()) === null, "the deleted agent's issue released");
  });

/** The TS host uses the real socket with an independent clock and a barrier before the job sweep. */
async function operations(engine: string) {
  const clock = { now: Date.now() };
  const provider = startReferenceProvider({ providerOps: true, secret: crypto.randomUUID(), now: () => clock.now });
  cleanups.push(() => provider.stop());
  const host = { now: clock.now, paused: false };
  class LocalTarget extends BrokerTarget {
    server?: Broker;
    override async start() {
      this.server = await startBroker({
        dir: this.dir,
        policyPath: this.policyPath,
        idleMs: 0,
        now: () => host.now,
        objectivesRetryMs: 100,
        objectivesProvider: new HttpObjectivesProvider({ url: provider.url, secret: () => provider.secret }),
      });
      const core = this.server.core;
      const due = core.objJobsDue.bind(core);
      core.objJobsDue = (limit) => (host.paused ? [] : due(limit));
    }
    override async stop() {
      await this.server?.stop();
    }
  }
  const target = engine === "ts" ? new LocalTarget(engine) : new BrokerTarget(engine);
  target.env.SCP_OBJECTIVES_URL = provider.url;
  target.env.SCP_OBJECTIVES_REF_SECRET = provider.secret;
  target.env.SCP_OBJECTIVES_SECRET_ENV = "SCP_OBJECTIVES_REF_SECRET";
  await target.start();
  const broker = new BrokerFixture(target);
  cleanups.push(async () => {
    await broker.closeWires();
    await target.dispose();
  });
  const human = await broker.human();
  const key = (n: number) => `pid:${n}:Thu-Oct-15-10:00:00-2026`;
  const lead = await broker.agent("lead", "codex", {}, { process: key(100), lineage: [key(100)] });
  await human.request("obj_space_create", { slug: "scp", key: "SCP" });
  await human.request("obj_space_member", { space: "local/scp", principal: "local/lead", role: "member", tree: true });
  const parent = (title: string) => human.request<{ id: string }>("obj_create", { space: "local/scp", kind: "project", title, agent: "local/lead" });
  const one = await parent("one");
  const two = await parent("two");
  const grant = async (item: string) => (await lead.request<{ token: string }>("grant", { name: "worker", objective: { kind: "issue", item } })).token;
  const claim = (token: string) => broker.agent("worker", "codex", {}, { process: key(200), session: key(200), lineage: [key(200), key(100)], grant: token });
  const db = new Database(join(target.dir, "relay.db"));
  cleanups.push(() => db.close());
  return { broker, provider, clock, host, human, lead, one, two, grant, claim, db };
}

for (const engine of providerOpsEngines) {
  for (const changed of [false, true])
    test(`two grants on one worker with ${changed ? "different" : "identical"} parents survive a lost answer [${engine}]`, async () => {
      const s = await operations(engine);
      const counts: number[] = [];
      const calls: string[] = [];
      const first = Promise.withResolvers<void>();
      const release = Promise.withResolvers<void>();
      cleanups.push(() => release.resolve());
      s.provider.barriers.after = async ({ method, params }) => {
        if (method !== "provider_grant_map" && method !== "obj_grant_map") return;
        counts.push(s.provider.db.query("SELECT seq FROM obj_events").all().length);
        calls.push(String(params.op_id));
        if (calls.length === 1) {
          first.resolve();
          await release.promise;
          return "drop";
        }
      };
      const grant = await s.grant(s.one.id);
      const worker = await s.claim(grant);
      await first.promise;
      expect(calls[0]).toMatch(/^g_[0-9]+_[0-9a-f]{32}$/);

      await worker.close();
      const reclaimed = await s.claim(grant);
      expect(reclaimed.id).toBe(worker.id);
      await reclaimed.close();
      const second = await s.claim(await s.grant(changed ? s.two.id : s.one.id));
      expect(second.id).toBe(worker.id);
      expect(calls).toHaveLength(1);
      await s.broker.closeWires();
      await s.broker.target.stop();
      release.resolve();
      await s.broker.target.start();
      const human = await s.broker.human();
      const children = () =>
        s.provider.db.query("SELECT id,parent FROM obj_items WHERE kind='issue' ORDER BY number").all() as { id: string; parent: string }[];
      await waitFor(() => calls.length >= 3, "first receipt replay and second spend");
      expect(calls).toHaveLength(3);
      expect(calls[1]).toBe(calls[0]);
      expect(calls[2]).not.toBe(calls[0]);
      expect(children().map((c) => c.parent)).toEqual([s.one.id, changed ? s.two.id : s.one.id]);
      expect(counts[1]).toBe(counts[0]!);
      expect(counts[2]).toBe(counts[0]! + 2);
      expect(s.provider.db.query("SELECT * FROM obj_grant_receipts").all()).toHaveLength(2);
      await waitFor(async () => {
        const list = await human.request<{ endpoints: { id: string; objective?: { item: string } }[] }>("list", { all: true });
        return list.endpoints.some((e) => e.id === worker.id && e.objective?.item === children()[1]!.id);
      }, "the second mapping on the worker");
    });
}

if (providerOpsEngines.includes("ts")) {
  test("a provider grant rolls back with the claim and survives a stop before dispatch [ts]", async () => {
    const s = await operations("ts");
    const calls: { method: string; op_id: unknown }[] = [];
    s.provider.barriers.before = ({ method, params }) => {
      if (method.endsWith("grant_map")) calls.push({ method, op_id: params.op_id });
    };
    const token = await s.grant(s.one.id);
    s.db.exec("CREATE TRIGGER reject_claim BEFORE INSERT ON audit WHEN NEW.event='scope_place' BEGIN SELECT RAISE(ABORT,'rollback'); END");
    await expect(s.claim(token)).rejects.toThrow();
    expect(s.db.query("SELECT * FROM obj_host_jobs").all()).toHaveLength(0);
    expect(calls).toEqual([]);
    s.db.exec("DROP TRIGGER reject_claim");
    s.host.paused = true;
    const worker = await s.claim(token);
    const jobs = s.db.query<{ op_id: string }, []>("SELECT json_extract(payload,'$.op_id') AS op_id FROM obj_host_jobs WHERE kind='provider_grant_map'");
    const queued = jobs.all();
    expect(queued).toHaveLength(1);
    await s.broker.closeWires();
    await s.broker.target.stop();
    expect(calls).toEqual([]);
    expect(jobs.all()).toEqual(queued);
    s.host.paused = false;
    await s.broker.target.start();
    await waitFor(() => !jobs.get(), "the recovered grant");
    expect(calls.length).toBeGreaterThan(0);
    for (const call of calls) expect(call).toEqual({ method: "provider_grant_map", op_id: queued[0]!.op_id });
    expect(s.provider.db.query("SELECT op_id FROM obj_grant_receipts").all()).toEqual(queued);
    const mapped = s.db.query<{ id: string | null }, [string]>("SELECT json_extract(objective,'$.item') AS id FROM endpoints WHERE id=?").get(worker.id);
    expect(s.provider.db.query("SELECT id, parent, agent FROM obj_items WHERE kind='issue'").all()).toEqual([
      { id: mapped?.id, parent: s.one.id, agent: worker.id },
    ]);
  });

  test("a final copy and finish survive a stop before dispatch [ts]", async () => {
    const s = await operations("ts");
    const calls: string[] = [];
    s.provider.barriers.before = ({ method }) => {
      if (method.endsWith("idem_store")) calls.push(method);
    };
    s.host.paused = true;
    const params = { item: s.one.id, text: "ready?", client_id: "copy" };
    const sent = await s.human.request<{ message: string }>("obj_ask", params);
    const jobs = () => s.db.query("SELECT * FROM obj_host_jobs WHERE kind='provider_idem_store'").all();
    expect(jobs()).toHaveLength(1);
    await s.broker.closeWires();
    await s.broker.target.stop();
    expect(calls).toEqual([]);
    s.host.paused = false;
    await s.broker.target.start();
    await waitFor(() => jobs().length === 0, "the recovered finish");
    expect(calls).toEqual(["provider_idem_store"]);
    const human = await s.broker.human();
    expect(await human.request("obj_ask", params)).toEqual(sent);
    expect(s.db.query("SELECT id FROM messages WHERE kind='request'").all()).toEqual([{ id: sent.message }]);
  });
}

for (const engine of providerOpsEngines) {
  for (const mode of ["store", "forget", "lost plan"])
    test(`a later sequence-one turn is isolated from an earlier ${mode} [${engine}]`, async () => {
      const s = await operations(engine);
      const db = s.provider.db;
      s.provider.holdFrames = true;
      s.db.query("UPDATE endpoints SET harness_session='sess-1' WHERE id=?").run(s.lead.id);
      const chat = async (valid: boolean) => {
        const { id } = await s.human.request<{ id: string }>("obj_chat_start", { item: s.one.id });
        db.query("UPDATE obj_chats SET state='ready',endpoint_id=? WHERE id=?").run(valid ? s.lead.id : "ep_missing", id);
        return id;
      };
      const a = await chat(mode !== "forget");
      const b = await chat(true);
      const send = (chat: string) => s.human.request<{ id?: string; seq: number }>("obj_chat_send", { chat, text: "hello", client_id: "same" });
      const release = Promise.withResolvers<void>();
      cleanups.push(() => release.resolve());
      const ops: string[] = [];
      const statuses: string[] = [];
      let lost = false;
      s.provider.barriers.before = async ({ method, params }) => {
        if (method === "provider_idem_store") {
          ops.push(String(params.expected_op));
          if (mode !== "lost plan" && ops.length === 1) await release.promise;
        }
      };
      s.provider.barriers.after = ({ method, params }, answer) => {
        if (method === "provider_idem_store") statuses.push((answer as { status: string }).status);
        if (mode === "lost plan" && method === "provider_send" && (params.params as { chat: string }).chat === b && !lost) {
          lost = true;
          return "drop";
        }
      };
      if (mode === "forget") expect(await refusal(send(a))).toBe("not_found");
      else expect(await send(a)).toMatchObject({ id: expect.any(String), seq: 1 });
      await waitFor(() => ops.length > 0, "A's finish");
      if (mode === "lost plan") {
        await waitFor(() => statuses.length > 0, "A stored");
        expect(await send(a)).toMatchObject({ seq: 1 });
      }
      if (mode !== "forget") s.clock.now += 86_400_000;
      if (mode === "lost plan") expect(await refusal(send(b))).toBe("unavailable");
      const next = await send(b);
      const messages = () => s.db.query("SELECT id FROM messages WHERE thread=?").all(`chat:${b}`);
      if (mode === "lost plan") {
        expect(next).toEqual({ seq: 1 });
        expect(messages()).toEqual([]);
      } else {
        expect(next).toMatchObject({ id: expect.any(String), seq: 1 });
        release.resolve();
        await waitFor(() => statuses.includes("stale") && statuses.includes("stored"), "A stale and B stored");
        expect(ops.filter((op) => op === ops[0])).toHaveLength(mode === "forget" ? 2 : 1);
        expect(new Set(ops).size).toBe(2);
        expect(messages()).toEqual([{ id: next.id }]);
      }
      expect(await send(b)).toEqual(next);
      expect(db.query("SELECT seq FROM obj_chat_messages WHERE chat=?").all(b)).toEqual([{ seq: 1 }]);
    });
}

if (providerOpsEngines.includes("ts"))
  test("a provider mapping whose confirmation was lost retries only the read [ts]", async () => {
    const s = await operations("ts");
    let maps = 0;
    let reads = 0;
    s.provider.barriers.after = ({ method }) => {
      if (method.endsWith("grant_map")) maps++;
      if (method === "obj_get" && ++reads === 1) return "drop";
    };
    await s.claim(await s.grant(s.one.id));
    const pending = () => s.db.query("SELECT payload FROM obj_host_jobs WHERE kind='provider_grant_map' AND attempts=1").get() as { payload: string } | null;
    const job = await waitFor(pending, "the saved grant answer");
    expect(JSON.parse(job.payload).mapping.item).toMatch(/^obj_/);
    s.host.now += 1000;
    await s.broker.restart();
    await waitFor(() => reads === 2, "second read");
    expect(maps).toBe(1);
    expect(s.provider.db.query("SELECT * FROM obj_grant_receipts").all()).toHaveLength(1);
  });

if (providerOpsEngines.includes("ts"))
  test("a grant whose answer was lost expires even if the provider collected its receipt [ts]", async () => {
    const s = await operations("ts");
    let calls = 0;
    s.provider.barriers.after = ({ method }) => {
      if (method.endsWith("grant_map")) {
        calls++;
        return "drop";
      }
    };
    await s.claim(await s.grant(s.one.id));
    const jobs = () => s.db.query("SELECT attempts FROM obj_host_jobs WHERE kind='provider_grant_map'").all() as { attempts: number }[];
    await waitFor(() => jobs()[0]?.attempts === 1, "lost answer queued");
    s.provider.db.exec("DELETE FROM obj_grant_receipts");
    s.clock.now += 86_400_000;
    s.host.now += 86_400_000;
    await s.broker.restart();
    await waitFor(() => jobs().length === 0, "expired spend retired");
    expect(calls).toBe(1);
    expect(s.provider.db.query("SELECT * FROM obj_items WHERE kind='issue'").all()).toHaveLength(1);
  });
