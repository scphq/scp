/** a broker in front of an external objectives provider (SPEC Appendix I): principals, messages, asks and answers cross the binding */
import { Database } from "bun:sqlite";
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
