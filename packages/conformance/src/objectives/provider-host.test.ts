/** a broker in front of an external objectives provider (SPEC Appendix I): principals, messages, asks and answers cross the binding */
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
