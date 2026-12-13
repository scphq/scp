import { expect } from "bun:test";
import hookEnv from "../../../spec/schema/broker/hook-env.json";
import { waitFor } from "../targets";
import { harnessKey, hookRpc, lstart } from "./hook";
import { type BrokerFixture, brokerSuite, test } from "./suite";
import { nativeBrokerTarget } from "./target";
import { type BrokerWire, refusal } from "./wire";

const ALLOW = `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n`;
const DENY = `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"The user denied this in swarm meta."}}}\n`;
const ARGS = ["claude", "PermissionRequest", "--whole"];
const INPUT = { command: "rm -rf build", description: "clean", nested: { list: [1, 2, 3], unicode: "é‮" } };

type Prompt = { id: string; endpoint: { id: string; address: string }; tool_name: string; tool_input: unknown };

const env = (broker: BrokerFixture, session = "perm") => ({
  ...broker.target.env,
  SCP_SESSION: session,
  SCP_TLDR_EVERY: "0",
  CLAUDECODE: "1",
  CLAUDE_PID: String(process.pid),
});
const request = (broker: BrokerFixture, session = "perm-session") => ({
  hook_event_name: "PermissionRequest",
  session_id: session,
  cwd: broker.target.home,
  permission_mode: "default",
  tool_name: "Bash",
  tool_input: INPUT,
});
const native = (broker: BrokerFixture) => nativeBrokerTarget(broker.target.name);

/** an operator connection with a start grant for `name`, and the agent that redeemed it, its tool surface on this test's harness session */
async function started(broker: BrokerFixture, name = "lead") {
  const operator = await broker.wire();
  const hello = await operator.hello({ operator: true });
  expect(hello.endpoint).toBeNull();
  expect(hello.capabilities).toContain("approvals");
  const grant = await operator.request<{ token: string }>("grant", { name, ttl_s: 600 });
  const agent = await broker.agent(
    name,
    "claude-code",
    { instance: `mcp-${name}` },
    { grant: grant.token, process: harnessKey(), session: "env:perm", harness_session: "perm-session" },
  );
  const note = await notified(operator, "started");
  expect(note).toEqual({ endpoint: { id: agent.id, address: `local/${name}` }, approvals: true });
  return { operator, agent };
}

async function notified(wire: BrokerWire, method: string, after = 0) {
  const frame = await waitFor(() => wire.frames.slice(after).find((f) => f.method === method && f.id === undefined), method);
  return frame.params as Record<string, unknown>;
}

/** a hook call held open on its own plain observer, as the native hook client makes it, from harness process `pid` started at `start` */
async function held(broker: BrokerFixture, session = "perm-session", pid = process.pid, start = lstart(process.pid)) {
  const wire = await broker.wire();
  await wire.hello({ observe: true });
  const vars: Record<string, string | undefined> = { ...env(broker), CLAUDE_PID: String(pid) };
  const origin = Date.now();
  const call = wire.call(
    "hook",
    {
      args: ARGS,
      payload: request(broker, session),
      cwd: broker.target.home,
      env: Object.fromEntries(hookEnv.flatMap((key) => (vars[key] === undefined ? [] : [[key, vars[key]!]]))),
      origin,
      ends: origin + 3500,
      ppid: process.pid,
      procs: [
        { pid: process.pid, ppid: process.ppid, start: lstart(process.pid), args: "bun test", comm: "bun" },
        ...(pid === process.pid ? [] : [{ pid, ppid: 1, start, args: "claude", comm: "claude" }]),
      ],
    },
    { timeoutMs: 30_000 },
  );
  return {
    wire,
    call: call.then(
      (frame) => (frame.result as { stdout?: string } | undefined)?.stdout ?? "",
      () => "",
    ),
  };
}

brokerSuite("broker approvals", (start) => {
  test("only a broker that serves operators lists approvals; the others refuse an operator", async () => {
    const broker = await start();
    const human = await broker.human();
    const answer = { id: "prm_0000000000000000", choice: "allow" };
    if (native(broker)) {
      expect(human.hello.capabilities).toContain("approvals");
      expect(await refusal(human.request("prompt_answer", answer))).toBe("unauthorized");
      return;
    }
    expect(human.hello.capabilities).not.toContain("approvals");
    expect(await refusal((await broker.wire()).hello({ operator: true }))).toBe("invalid_params");
    expect(await refusal(human.request("prompt_answer", answer))).toBe("method_not_found");
  });

  test("an operator hello goes alone, announces local addresses and is no agent's shell; it only grants and answers", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const refused = async (params: Record<string, unknown>) =>
      refusal((await broker.wire()).request("hello", { protocol: "scp/1", ...params }, { unchecked: true }));
    expect(await refused({ operator: true, capabilities: ["local_addresses"], human: true })).toBe("invalid_params");
    expect(await refused({ operator: true, capabilities: ["local_addresses"], claim: { handle: "x" } })).toBe("invalid_params");
    expect(await refused({ operator: "yes", capabilities: ["local_addresses"] })).toBe("invalid_params");
    expect(await refused({ operator: true })).toBe("invalid_params");
    await broker.agent("shell-owner", "claude-code", {}, { process: harnessKey(), session: "env:owner" });
    expect(await refused({ operator: true, capabilities: ["local_addresses"], lineage: [harnessKey()] })).toBe("unauthorized");
    const operator = await broker.wire();
    await operator.hello({ operator: true });
    expect(await refusal(operator.request("list"))).toBe("unauthorized");
    expect(await refusal(operator.request("send", { to: "local/shell-owner", body: "x" }))).toBe("unauthorized");
    expect(await refusal(operator.request("grant", { name: "lead", under: "local/shell-owner" }))).toBe("invalid_params");
    expect(await refusal(operator.request("grant", { name: "lead", ttl_s: 601 }))).toBe("invalid_params");
  });

  test("the operator allows once or denies its member's prompt, whole, and no other connection answers it", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const human = await broker.human();
    const other = await broker.wire();
    await other.hello({ operator: true });
    const observer = await broker.observer();
    const ask = async () => {
      const seen = operator.frames.length;
      const running = hookRpc(broker, ARGS, request(broker), env(broker));
      const prompt = (await notified(operator, "prompt", seen)).prompt as Prompt;
      expect(prompt.endpoint).toEqual({ id: agent.id, address: "local/lead" });
      expect(prompt.tool_name).toBe("Bash");
      expect(prompt.tool_input).toEqual(INPUT);
      return { prompt, running };
    };
    const first = await ask();
    for (const wire of [human, agent, observer]) {
      expect(await refusal(wire.request("prompt_answer", { id: first.prompt.id, choice: "allow" }))).toBe("unauthorized");
    }
    expect(await refusal(other.request("prompt_answer", { id: first.prompt.id, choice: "allow" }))).toBe("not_found");
    expect(other.frames.some((f) => f.method === "prompt")).toBe(false);
    await operator.request("prompt_answer", { id: first.prompt.id, choice: "deny" });
    expect((await first.running).stdout).toBe(DENY);
    expect(await notified(operator, "prompt_end")).toEqual({ id: first.prompt.id, reason: "answered" });
    expect(await refusal(operator.request("prompt_answer", { id: first.prompt.id, choice: "allow" }))).toBe("not_found");
    const second = await ask();
    await operator.request("prompt_answer", { id: second.prompt.id, choice: "allow" });
    const run = await second.running;
    expect(run.stdout).toBe(ALLOW);
    expect(Math.max(...run.deadlines)).toBeGreaterThan(500_000);
  });

  test("a prompt reaches only a member's bound session and only a whole request; otherwise the hook prints nothing", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator } = await started(broker);
    const human = await broker.human();
    const minted = await human.request<{ token: string }>("grant", { name: "w1", under: "local/lead" });
    await broker.agent(
      "w1",
      "claude-code",
      { instance: "mcp-w1" },
      { grant: minted.token, process: harnessKey(), session: "env:w1", harness_session: "w1-session" },
    );
    await broker.agent("solo", "claude-code", { instance: "mcp-solo" }, { process: harnessKey(), session: "env:solo", harness_session: "solo-session" });
    const quiet = async (args: string[], payload: Record<string, unknown>, session?: string) => {
      const run = await hookRpc(broker, args, payload, env(broker, session));
      expect(run.stdout).toBe("");
    };
    await quiet(["claude", "PermissionRequest"], request(broker));
    await quiet(ARGS, request(broker, "w1-session"), "w1");
    await quiet(ARGS, request(broker, "solo-session"), "solo");
    await quiet(ARGS, request(broker, "unbound-session"), "unbound");
    await quiet(ARGS, { ...request(broker), agent_id: "aceb553c19f223c70", agent_type: "Explore" });
    await quiet(ARGS, { ...request(broker), permission_mode: "dontAsk" });
    await quiet(ARGS, { ...request(broker), tool_name: "AskUserQuestion" });
    await quiet(ARGS, { ...request(broker), tool_input: { ratio: 1.5 } });
    await quiet(ARGS, { ...request(broker), tool_input: { text: "x".repeat(65_537) } });
    expect(operator.frames.some((f) => f.method === "prompt")).toBe(false);
  });

  test("a prompt is withdrawn when its hook call ends, and approvals end with the operator's connection", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator } = await started(broker);
    const hook = await held(broker);
    const prompt = (await notified(operator, "prompt")).prompt as Prompt;
    await hook.wire.close();
    expect(await notified(operator, "prompt_end")).toEqual({ id: prompt.id, reason: "withdrawn" });
    expect(await refusal(operator.request("prompt_answer", { id: prompt.id, choice: "allow" }))).toBe("not_found");
    const seen = operator.frames.length;
    const running = hookRpc(broker, ARGS, request(broker), env(broker));
    await notified(operator, "prompt", seen);
    await operator.close();
    expect((await running).stdout).toBe("");
    const again = await broker.wire();
    await again.hello({ operator: true });
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
    expect(again.frames.some((f) => f.method === "prompt")).toBe(false);
  });

  test("a start grant joins only the endpoint it creates, once, and a reclaim with it ends approvals", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const operator = await broker.wire();
    await operator.hello({ operator: true });
    const grant = await operator.request<{ token: string }>("grant", { name: "lead" });
    const claim = { grant: grant.token, process: harnessKey(), session: "env:perm", harness_session: "perm-session" };
    const first = await broker.agent("lead", "claude-code", { instance: "mcp-1" }, claim);
    expect((await notified(operator, "started")).approvals).toBe(true);
    await first.close();
    const seen = operator.frames.length;
    await broker.agent("lead", "claude-code", { instance: "mcp-2" }, claim);
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
    expect(operator.frames.slice(seen).some((f) => f.method === "prompt" || f.method === "started")).toBe(false);
  });

  test("an agent a member starts with its grant is a member; a takeover ends approvals and withdraws the open prompt", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const minted = await agent.request<{ token: string }>("grant", { name: "w1" });
    await broker.agent(
      "w1",
      "claude-code",
      { instance: "mcp-w1" },
      { grant: minted.token, process: harnessKey(), session: "env:w1", harness_session: "w1-session" },
    );
    let seen = operator.frames.length;
    const worker = hookRpc(broker, ARGS, request(broker, "w1-session"), env(broker, "w1"));
    const asked = (await notified(operator, "prompt", seen)).prompt as Prompt;
    expect(asked.endpoint.address).toBe("local/w1");
    await operator.request("prompt_answer", { id: asked.id, choice: "allow" });
    expect((await worker).stdout).toBe(ALLOW);
    const old = await broker.agent("old");
    await old.close();
    seen = operator.frames.length;
    const hook = await held(broker);
    const open = (await notified(operator, "prompt", seen)).prompt as Prompt;
    await (await broker.human()).request("rename", { endpoint: "local/lead", handle: "old", take_over: true });
    expect(await notified(operator, "prompt_end", seen)).toEqual({ id: open.id, reason: "withdrawn" });
    expect(await hook.call).toBe("");
    expect(await refusal(operator.request("prompt_answer", { id: open.id, choice: "allow" }))).toBe("not_found");
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
    expect(operator.frames.slice(seen).filter((f) => f.method === "prompt")).toHaveLength(1);
  });

  test("another process taking over a member's endpoint is no member", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    await agent.close();
    const seen = operator.frames.length;
    const next = await broker.agent(
      "lead",
      "claude-code",
      { instance: "mcp-next" },
      { process: "pid:999992:other", session: "env:next", harness_session: "next-session" },
    );
    expect(next.id).toBe(agent.id);
    const hook = await held(broker, "next-session", 999992, "other");
    expect(await hook.call).toBe("");
    expect(operator.frames.slice(seen).some((f) => f.method === "prompt")).toBe(false);
  });
});
