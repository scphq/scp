import { Database } from "bun:sqlite";
import { afterEach, expect, spyOn, test } from "bun:test";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { type Broker, RelayClient, startBroker } from "@scp-dev/broker";
import { startFakeHubServer } from "@scp-dev/broker/testing";
import { type Envelope, FakeJudgeClient, HttpObjectivesProvider, ObjectivesClient } from "@scp-dev/core";
import { waitFor } from "../targets";
import { startReferenceProvider } from "./reference-provider";

const cleanups: (() => Promise<void> | void)[] = [];
afterEach(async () => {
  for (const fn of cleanups.splice(0).reverse()) await fn();
});

async function setup(home: "provider" | "built-in" | "org") {
  const root = mkdtempSync(join(tmpdir(), "scp-chat-"));
  cleanups.push(() => rmSync(root, { recursive: true, force: true }));
  const fake = startFakeHubServer({ tokens: { t: { user: "team", tokenId: "test" } } });
  cleanups.push(() => fake.stop());
  const ref = home === "provider" ? startReferenceProvider({ secret: crypto.randomUUID() }) : null;
  if (ref) cleanups.push(() => ref.stop());
  const provider = ref && new HttpObjectivesProvider({ url: ref.url, secret: () => ref.secret });
  const machine = async (name: string) => {
    const broker = await startBroker({
      dir: join(root, name),
      policyPath: join(root, "policy.json"),
      idleMs: 0,
      bridge: { url: fake.url, token: "t", machine: name },
      objChatCommand: ["sh", "-c", 'cd "$SCP_DIR" && cat > tmp && mv tmp input && exec sleep 30'],
      ...(name === "a" && provider ? { objectivesProvider: provider } : {}),
    });
    cleanups.push(() => broker.stop());
    await waitFor(() => broker.bridge!.status().connected, name);
    return broker;
  };
  const connect = async (broker: Broker) => {
    const client = await RelayClient.connect(broker.socket);
    cleanups.push(() => client.close());
    return client;
  };
  const a = await machine("a");
  const b = await machine("b");
  const human = await connect(a);
  await human.hello({ human: true, tty: true });
  const org = home === "org";
  const lead = await connect(org ? b : a);
  await lead.hello({ claim: { handle: "lead", harness: "claude" } });
  await lead.request("event", { kind: "session_start", session_id: "session-1" });
  const agent = org ? "team/b/lead" : "local/lead";
  const space = org ? "team/scp" : "local/scp";
  const mirror = (address: string) => waitFor(() => a.core.objPrincipalRecords().find((p) => p.address === address), address);
  if (org) await mirror(agent);
  const obj = new ObjectivesClient((method, params) => human.request(method, params));
  await human.request("obj_space_create", { slug: "scp", key: "SCP", org });
  await obj.spaceMember({ space, principal: agent, role: "member", tree: true });
  const item = await obj.create({ space, kind: "project", title: "Plan", agent });
  const { id: chat, endpoint } = await obj.call<{ id: string; endpoint: string }>("obj_chat_start", { item: item.id });
  const path = join(root, org ? "b" : "a", "input");
  await waitFor(() => existsSync(path), "launcher input");
  const input = JSON.parse(readFileSync(path, "utf8"));
  expect(input.chat).toBe(chat);
  const launcher = await connect(b);
  const { endpoint: dest } = await launcher.hello({ claim: { handle: endpoint, harness: "obj-chat", exact: true, labels: { obj_chat: chat } } });
  const ready = { chat, state: "ready", token: input.token };
  if (org) {
    expect(await launcher.request("obj_chat_state", ready)).toEqual({ state: "ready" });
  } else {
    // Simulate first ready at the local home as the mirrored launcher on b.
    const remote = await mirror(`team/b/${endpoint}`);
    if (provider) await obj.chatMessages(chat);
    const caller = { principal: String(remote.id), kind: "agent" as const, name: endpoint, steward: false, read_only: false };
    const state = provider ? await provider.call(caller, "obj_chat_state", ready) : a.core.objCallAs(caller, "obj_chat_state", ready);
    expect(state).toEqual({ state: "ready" });
  }
  const inbox = async () => (await launcher.request<{ messages: Envelope[] }>("inbox", {})).messages;
  const forward = spyOn(a.bridge!, "forward");
  const objForward = spyOn(a.bridge!, "objForward");
  return { a, b, root, hub: fake.hub("team"), ref, obj, chat, launcher, dest: dest!.id, inbox, forward, objForward };
}

for (const home of ["provider", "built-in"] as const) {
  for (const held of [false, true]) {
    test(`${home} refuses a broker-local turn bound to another machine${held ? " before a hub hold" : ""}`, async () => {
      const { a, root, hub, ref, obj, chat, inbox, forward, objForward } = await setup(home);
      const db = ref?.db ?? new Database(join(root, "a", "relay.db"), { readonly: true });
      if (!ref) cleanups.push(() => db.close());
      const reports: unknown[] = [];
      if (ref) {
        ref.barriers.before = ({ method, params }) => {
          if (method === "obj_chat_unsend" || method === "obj_chat_sent") reports.push({ method, params });
        };
      }
      const unsend = spyOn(a.core.objectives, "chatUnsend");
      const judge = new FakeJudgeClient([JSON.stringify({ verdict: "hold", categories: ["private"], reason: "test", redactions: [] })]);
      if (held) {
        hub.configureJudge(
          {
            mode: "enforce",
            fail: "open",
            timeout_s: 5,
            boundaries: [{ from: "*", to: "*" }],
            model: { id: "test/judge", effort: "medium", key_env: "TEST_KEY" },
          },
          { env: { TEST_KEY: "test" }, client: () => judge },
        );
      }
      const send = () => (held ? obj.call("obj_chat_send", { chat, text: "internal numbers", client_id: "turn" }) : obj.chatSend(chat, "internal numbers"));
      const refusal = { code: "not_found", message: "a broker-local chat cannot be delivered to another machine" };
      const result = await send().catch(({ code, message }) => ({ code, message }));
      const history = await obj.chatMessages(chat);
      const row = db.query("SELECT from_kind FROM obj_chat_messages WHERE chat = ? AND seq = 1").get(chat);
      expect({ result, forwards: forward.mock.calls.length, row, history }).toEqual({
        result: refusal,
        forwards: 0,
        row: { from_kind: "unsent" },
        history: { messages: [], next: 0, state: "ready" },
      });
      expect(objForward).not.toHaveBeenCalled();
      expect(await inbox()).toEqual([]);
      expect(judge.calls).toBe(0);
      if (held) expect(hub.holds()).toEqual([]);
      if (ref) expect(reports).toEqual([{ method: "obj_chat_unsend", params: { chat, seq: 1 } }]);
      else expect(unsend.mock.calls).toEqual([[chat, 1]]);
      if (held) {
        await expect(send()).rejects.toMatchObject(refusal);
        expect(db.query("SELECT from_kind FROM obj_chat_messages WHERE chat = ? AND seq = 2").get(chat)).toEqual({ from_kind: "unsent" });
      }
    }, 20_000);
  }
}

test("an org chat delivers a tagged turn to another machine and receives its reply", async () => {
  const { b, obj, chat, launcher, dest, forward, objForward } = await setup("org");
  const { id, seq } = await obj.chatSend(chat, "question");
  expect(objForward.mock.calls.map((call) => call[1])).toEqual(["obj_chat_send"]);
  expect(forward).not.toHaveBeenCalled();
  const turn = await waitFor(() => b.core.delivered(dest, id), "org chat turn");
  expect(turn).toMatchObject({ thread: `chat:${chat}`, body: { text: "question" }, obj: { type: "chat", chat } });
  expect(await obj.chatMessages(chat)).toMatchObject({ messages: [{ seq, from: "human", text: "question" }], next: seq });
  await launcher.request("obj_chat_reply", { chat, text: "answer", client_id: `${chat}:${id}` });
  expect(await obj.chatMessages(chat, { after: seq })).toMatchObject({ messages: [{ seq: 2, from: "chat", text: "answer" }], next: 2 });
  await obj.chatEnd(chat);
}, 20_000);
