import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import hookEnv from "../../../spec/schema/broker/hook-env.json";
import { waitFor } from "../targets";
import { harnessKey, hookRpc, lstart } from "./hook";
import { type BrokerFixture, brokerSuite, test } from "./suite";
import { nativeBrokerTarget } from "./target";
import { type BrokerWire, refusal } from "./wire";

const ALLOW = `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"allow"}}}\n`;
const DENY = `{"hookSpecificOutput":{"hookEventName":"PermissionRequest","decision":{"behavior":"deny","message":"The user denied this."}}}\n`;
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
async function started(broker: BrokerFixture, name = "lead", process = harnessKey()) {
  const operator = await broker.wire();
  const hello = await operator.hello({ operator: true });
  expect(hello.endpoint).toBeNull();
  expect(hello.capabilities).toContain("approvals");
  const grant = await operator.request<{ token: string; env: unknown }>("grant", { name, ttl_s: 600 });
  expect(grant.env).toEqual({ SCP_GRANT: grant.token, SCP_NAME: name, SCP_ROOT: "1" });
  const agent = await broker.agent(
    name,
    "claude-code",
    { instance: `mcp-${name}` },
    { grant: grant.token, process, session: "env:perm", harness_session: "perm-session" },
  );
  const note = await notified(operator, "started");
  expect(note).toEqual({ endpoint: { id: agent.id, address: `local/${name}` }, placed: true, approvals: true });
  return { operator, agent };
}

async function notified(wire: BrokerWire, method: string, after = 0) {
  const frame = await waitFor(() => wire.frames.slice(after).find((f) => f.method === method && f.id === undefined), method);
  return frame.params as Record<string, unknown>;
}

/** a hook call held open on its own plain observer, as the native hook client makes it, from harness process `pid` started at `start` */
async function held(broker: BrokerFixture, session = "perm-session", pid = process.pid, start = lstart(process.pid), input: unknown = INPUT) {
  const wire = await broker.wire();
  await wire.hello({ observe: true });
  const vars: Record<string, string | undefined> = { ...env(broker), CLAUDE_PID: String(pid) };
  const origin = Date.now();
  const call = wire.call(
    "hook",
    {
      args: ARGS,
      payload: { ...request(broker, session), tool_input: input },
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

  test("a member's request whose cwd is not plain prints nothing and its operator hears why it waits in the session", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const run = await hookRpc(broker, ARGS, { ...request(broker), cwd: `/${"x".repeat(300)}` }, env(broker));
    expect(run.stdout).toBe("");
    expect(await notified(operator, "prompt_withheld")).toEqual({
      endpoint: { id: agent.id, address: "local/lead" },
      reason: "its cwd is over 256 bytes",
    });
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

  test("a hook of another harness instance taking over a member whose holder is gone ends it as a process", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker, "lead", "pid:999994:conformance");
    const seen = operator.frames.length;
    const payload = {
      hook_event_name: "PostToolUse",
      session_id: "perm-session",
      cwd: broker.target.home,
      tool_name: "Bash",
      tool_input: INPUT,
      tool_response: {},
    };
    await hookRpc(broker, ["claude", "PostToolUse"], payload, env(broker));
    expect(await notified(operator, "member_end", seen)).toMatchObject({ endpoint: { id: agent.id }, reason: "process" });
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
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
    expect(await notified(operator, "member_end", seen)).toEqual({ endpoint: { id: agent.id, address: "local/lead" }, reason: "incarnation" });
    const hook = await held(broker, "next-session", 999992, "other");
    expect(await hook.call).toBe("");
    expect(operator.frames.slice(seen).some((f) => f.method === "prompt")).toBe(false);
  });

  test("a resume or a wake ticket keeps membership; a resume that is no token is refused", async () => {
    const tickets = `cat > /dev/null; printf %s "$SCP_WAKE_TICKET" >> "$HOME/tickets"`;
    const broker = await start({ files: { "config/scp/wakers.json": JSON.stringify({ vm: { command: ["sh", "-c", tickets], timeout_s: 2 } }) } });
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const refused = await broker.wire();
    const claim = { handle: "lead", harness: "claude-code", process: "pid:999995:other", session: "env:x", harness_session: "x-session" };
    for (const resume of [null, 0, false]) {
      expect(await refusal(refused.request("hello", { protocol: "scp/1", capabilities: ["local_addresses"], resume, claim }, { unchecked: true }))).toBe(
        "invalid_params",
      );
    }
    await agent.close();
    const again = await broker.wire();
    const resumed = await again.hello({
      resume: agent.hello.token,
      instance: "mcp-again",
      harness_session: "perm-session",
      process: harnessKey(),
      session: "env:perm",
    });
    expect(resumed.endpoint?.id).toBe(agent.id);
    let seen = operator.frames.length;
    const first = await held(broker);
    const one = (await notified(operator, "prompt", seen)).prompt as Prompt;
    await operator.request("prompt_answer", { id: one.id, choice: "allow" });
    expect(await first.call).toBe(ALLOW.trimEnd());
    const peer = await broker.agent("peer");
    const record = JSON.stringify({ via: "vm", harness: "claude-code", session: "s-42", cwd: "/work", argv: ["claude", "--resume", "s-42"] });
    await again.request("hibernate", { wake: "vm", ref: record });
    await again.close();
    await peer.request("send", { to: "lead", body: "back?" });
    const path = join(broker.target.home, "tickets");
    await waitFor(() => existsSync(path) && readFileSync(path, "utf8").length > 0, "revive waker run", 5000);
    const ticket = readFileSync(path, "utf8");
    const revived = await broker.agent(
      "lead",
      "claude-code",
      { instance: "mcp-revived" },
      { process: "pid:999993:conformance", session: "after", harness_session: "after-session", ticket },
    );
    expect(revived.id).toBe(agent.id);
    seen = operator.frames.length;
    const second = await held(broker, "after-session", 999993, "conformance");
    const two = (await notified(operator, "prompt", seen)).prompt as Prompt;
    expect(two.endpoint.id).toBe(agent.id);
    await operator.request("prompt_answer", { id: two.id, choice: "deny" });
    expect(await second.call).toBe(DENY.trimEnd());
    expect(operator.frames.some((f) => f.method === "member_end")).toBe(false);
  });

  test("another operator's start grant, or a newer tool surface of the session, takes a member out first", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator } = await started(broker);
    const other = await broker.wire();
    await other.hello({ operator: true });
    const grant = await other.request<{ token: string }>("grant", { name: "lead" });
    const hook = await held(broker);
    const open = (await notified(operator, "prompt")).prompt as Prompt;
    const newer = await broker.agent(
      "lead",
      "claude-code",
      { instance: "mcp-newer" },
      { grant: grant.token, process: harnessKey(), session: "env:perm", harness_session: "perm-session" },
    );
    expect(await notified(operator, "member_end")).toEqual({ endpoint: { id: newer.id, address: "local/lead" }, reason: "reclaim" });
    expect(await notified(operator, "prompt_end")).toEqual({ id: open.id, reason: "withdrawn" });
    expect(await hook.call).toBe("");
    expect(await notified(other, "started")).toEqual({ endpoint: { id: newer.id, address: "local/lead" }, placed: false, approvals: false });
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
  });

  test("a newer tool surface of the member's session takes it out", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const newer = await broker.agent(
      "lead",
      "claude-code",
      { instance: "mcp-newer" },
      { process: harnessKey(), session: "env:perm", harness_session: "perm-session" },
    );
    expect(newer.id).toBe(agent.id);
    expect(await notified(operator, "member_end")).toEqual({ endpoint: { id: agent.id, address: "local/lead" }, reason: "reclaim" });
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
  });

  test("a refused takeover leaves its prompt answerable; a committed one takes the member out", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const worker = await agent.request<{ token: string }>("grant", { name: "w1" });
    const w1 = await broker.agent(
      "w1",
      "claude-code",
      { instance: "mcp-w1" },
      { grant: worker.token, process: harnessKey(), session: "env:w1", harness_session: "w1-session" },
    );
    const hook = await held(broker, "w1-session");
    const open = (await notified(operator, "prompt")).prompt as Prompt;
    await agent.close();
    const human = await broker.human();
    expect(await refusal(human.request("rename", { endpoint: "local/w1", handle: "lead", take_over: true }))).toBe("scope_refused");
    await operator.request("prompt_answer", { id: open.id, choice: "allow" });
    expect(await hook.call).toBe(ALLOW.trimEnd());
    expect(operator.frames.some((f) => f.method === "member_end")).toBe(false);
    const old = await broker.agent("old");
    await old.close();
    await human.request("rename", { endpoint: "local/w1", handle: "old", take_over: true });
    expect(await notified(operator, "member_end")).toEqual({ endpoint: { id: w1.id, address: "local/old" }, reason: "takeover" });
  });

  test("a background hand-off of a member's session takes the member out", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const origin = await broker.hook({ handle: "lead", process: harnessKey(), session: "env:perm", harness_session: "perm-session" });
    await origin.request("event", { kind: "tool", session_id: "perm-session" });
    await origin.close();
    const key = (pid: number) => `pid:${pid}:Thu-Oct-15-10:00:00-2026`;
    const fork = { process: key(1), session: key(1), lineage: [key(1)], harness_session: "fork-a", harness_origin: "perm-session", harness_handoff: true };
    const first = await broker.hook({ handle: "app", ...fork });
    await Bun.sleep(5);
    const moved = await broker.hook({ handle: "app", ...fork });
    expect(moved.hello.endpoint).toMatchObject({ id: first.hello.endpoint?.id, address: "local/lead" });
    expect(await notified(operator, "member_end")).toMatchObject({ endpoint: { id: agent.id }, reason: "takeover" });
  });

  test("a start grant spends at its first presentation, a hook's included, and places nothing once its operator is gone", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const operator = await broker.wire();
    await operator.hello({ operator: true });
    const grant = await operator.request<{ token: string }>("grant", { name: "lead" });
    const hook = await broker.hook({ handle: "lead", process: harnessKey(), session: "env:perm", grant: grant.token });
    expect(await notified(operator, "started")).toEqual({ endpoint: { id: hook.hello.endpoint!.id, address: "local/lead" }, placed: false, approvals: false });
    await broker.agent(
      "lead",
      "claude-code",
      { instance: "mcp-lead" },
      { grant: grant.token, process: harnessKey(), session: "env:perm", harness_session: "perm-session" },
    );
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
    const gone = await broker.wire();
    await gone.hello({ operator: true });
    const unused = await gone.request<{ token: string }>("grant", { name: "late" });
    await gone.close();
    const late = await broker.agent(
      "late",
      "claude-code",
      { instance: "mcp-late" },
      { grant: unused.token, process: "pid:999996:conformance", session: "env:late", harness_session: "late-session" },
    );
    expect(late.hello.endpoint).toMatchObject({ address: "local/late", parent: null });
    expect(operator.frames.filter((f) => f.method === "started")).toHaveLength(1);
    // a grant its placement ignored confers what no grant does: no durable spawn ref, which only a spawn holding its worker gives
    const ref = JSON.stringify({ harness: "claude-code", session: "late-s", cwd: "/w", argv: ["claude", "--resume", "late-s"], idle_s: 60 });
    expect(await refusal(late.request("wake", { via: "spawn-resume", ref }))).toBe("unauthorized");
    const plain = await broker.agent("plain", "claude-code", {}, { process: "pid:999997:conformance", session: "env:plain" });
    expect(await refusal(plain.request("wake", { via: "spawn-resume", ref }))).toBe("unauthorized");
    await broker.target.stop();
    const db = new Database(join(broker.target.dir, "relay.db"), { readonly: true });
    try {
      const hash = new Bun.CryptoHasher("sha256").update(unused.token).digest("hex");
      expect(db.query<{ used_by: string | null }, [string]>("SELECT used_by FROM grants WHERE token_hash = ?").get(hash)).toEqual({
        used_by: null,
      });
    } finally {
      db.close();
    }
  });

  test("a claim that creates its endpoint with a start grant and hands off an older session joins no set", async () => {
    const broker = await start();
    if (!native(broker)) return;
    // a session that ended holds no hook activity, so a claim that creates its endpoint hands it off at once
    const origin = await broker.hook({ handle: "old", process: "pid:999981:conformance", session: "env:old", harness_session: "origin-s" });
    await origin.request("event", { kind: "tool", session_id: "origin-s" });
    await origin.request("event", { kind: "session_end" });
    await origin.close();
    await Bun.sleep(5);
    const operator = await broker.wire();
    await operator.hello({ operator: true });
    const grant = await operator.request<{ token: string }>("grant", { name: "lead" });
    const fork = await broker.agent(
      "lead",
      "claude-code",
      { instance: "mcp-fork" },
      { grant: grant.token, process: harnessKey(), session: "env:perm", harness_session: "perm-session", harness_origin: "origin-s", harness_handoff: true },
    );
    expect(fork.hello.endpoint).toMatchObject({ address: "local/old" });
    expect(await notified(operator, "started")).toEqual({ endpoint: { id: fork.id, address: "local/old" }, placed: true, approvals: false });
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
    expect(operator.frames.some((f) => f.method === "prompt")).toBe(false);
  });

  test("a relink that takes over a member's endpoint withdraws its open prompt and refuses its answer", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator, agent } = await started(broker);
    const surface = await broker.hook({ handle: "lead", process: harnessKey(), session: "env:perm", harness_session: "perm-session" });
    await surface.request("event", { kind: "tool", session_id: "perm-session" });
    const hook = await held(broker);
    const open = (await notified(operator, "prompt")).prompt as Prompt;
    await Bun.sleep(5);
    const fresh = await broker.agent(
      "other",
      "claude-code",
      {},
      { process: "pid:999982:conformance", session: "env:fresh", harness_session: "fresh-a", harness_origin: "perm-session" },
    );
    const human = await broker.human();
    const pair = { endpoint: fresh.id, from: "other", to: "lead", by: "origin", live: true };
    expect(await human.request("relink", { dry_run: true, live: true })).toEqual({ relinked: [pair] });
    expect(await human.request("relink", { live: true })).toMatchObject({ relinked: [{ ...pair, retired: agent.id }] });
    expect(await notified(operator, "member_end")).toMatchObject({ endpoint: { id: agent.id }, reason: "takeover" });
    expect(await notified(operator, "prompt_end")).toEqual({ id: open.id, reason: "withdrawn" });
    expect(await hook.call).toBe("");
    expect(await refusal(operator.request("prompt_answer", { id: open.id, choice: "allow" }))).toBe("not_found");
  });

  test("an operator reaches nothing but grant and prompt_answer, objectives included", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const operator = await broker.wire();
    await operator.hello({ operator: true });
    for (const [method, params] of [
      ["obj_watch", { off: true }],
      ["obj_spaces", {}],
      ["inbox", {}],
      ["list", {}],
      ["peers", {}],
    ] as const) {
      expect(await refusal(operator.request(method, params, { unchecked: true })), method).toBe("unauthorized");
    }
  });

  test("an unanswered prompt expires by the broker's clock and cannot be answered after", async () => {
    const broker = await start({ env: { SCP_TEST_HOOKS: "1", SCP_TEST_PROMPT_WAIT_MS: "1500" } });
    if (!native(broker)) return;
    const { operator } = await started(broker);
    const hook = await held(broker);
    const open = (await notified(operator, "prompt")).prompt as Prompt;
    expect(await hook.call).toBe("");
    expect(await notified(operator, "prompt_end")).toEqual({ id: open.id, reason: "expired" });
    expect(await refusal(operator.request("prompt_answer", { id: open.id, choice: "allow" }))).toBe("not_found");
  });

  test("an operator that cannot keep up is closed, ending its tree's approvals", async () => {
    const broker = await start();
    if (!native(broker)) return;
    const { operator } = await started(broker);
    // the operator reads nothing more: each prompt's frame waits in the broker, beyond what the kernel holds, until the broker's own
    // 4 MiB bound closes the connection
    operator.pause();
    const big = "x".repeat(60_000);
    let opened = 0;
    for (let i = 0; i < 300; i++) {
      const hook = await held(broker, "perm-session", process.pid, lstart(process.pid), { command: `${big}${i}` });
      let answered = false;
      void hook.call.then(() => {
        answered = true;
      });
      // a prompt has opened once its hook's deadline moved; a hook answered without one found no operator
      const moved = () => hook.wire.frames.some((frame) => frame.method === "hook_deadline");
      await waitFor(() => moved() || answered, "the prompt opening or its hook answering");
      const open = moved();
      await hook.wire.close();
      if (!open) break;
      opened++;
    }
    expect(opened * 60_000).toBeGreaterThan(4 * 1024 * 1024);
    operator.resume();
    await waitFor(() => operator.closed, "the operator closed", 15_000);
    expect((await hookRpc(broker, ARGS, request(broker), env(broker))).stdout).toBe("");
  });
});
