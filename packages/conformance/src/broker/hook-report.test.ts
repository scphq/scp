import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { join } from "node:path";
import { harnessKey, hookRpc } from "./hook";
import { brokerSuite, test } from "./suite";
import { cli } from "./target";
import { type BrokerWire, refusal, type View } from "./wire";

const method = "first_tool_call";
const marked = { hook_note: "no_hook_reported" };
const claim = () => ({ handle: "subject", harness: "codex", process: harnessKey(), session: "env:subject" });

async function row(reader: BrokerWire, id: string, method = "list") {
  const { endpoints } = await reader.request<{ endpoints: View[] }>(method, { all: true });
  return endpoints.find((e) => e.id === id);
}

brokerSuite("broker hook reports", (start) => {
  test("the first tool call marks only the visible local row until the owning hook reports", async () => {
    const broker = await start();
    const parent = await broker.agent("parent");
    const { token } = await parent.request<{ token: string }>("grant", { name: "subject", spawn: true });
    const subject = await broker.agent("subject", "codex", {}, { ...claim(), grant: token });
    const other = await broker.agent("other");
    expect(subject.hello.capabilities).toContain(method);
    expect(await row(subject, subject.id)).not.toHaveProperty("hook_note");
    expect(await subject.request(method)).toEqual(marked);
    expect(await subject.request(method)).toEqual(marked);
    const hook = await broker.hook(claim());
    expect(hook.hello.endpoint?.id).toBe(subject.id);
    for (const view of ["list", "snapshot"]) {
      expect(await row(parent, subject.id, view)).toMatchObject(marked);
      expect(await row(other, subject.id, view)).toBeUndefined();
    }
    expect(await subject.request("whoami")).not.toHaveProperty("hook_note");
    expect(await hook.request("prompted")).toMatchObject({ prompted: true });
    expect(await row(subject, subject.id)).not.toHaveProperty("hook_note");
    expect(await subject.request(method)).toEqual({});
  });

  test("status groups marked roots under one action and list keeps each note inline", async () => {
    const broker = await start();
    const subject = await broker.agent("subject", "codex", {}, claim());
    const another = await broker.agent("another", "codex", {}, { session: "env:another", process: harnessKey() });
    const run = (verb: string) => {
      const result = Bun.spawnSync([process.execPath, "--no-env-file", cli, verb], { env: broker.target.env, stdin: "ignore" });
      expect(result.exitCode, result.stderr.toString()).toBe(0);
      return result.stdout.toString();
    };
    expect(run("status")).not.toContain("no swarm hook reported");
    await subject.request(method);
    await another.request(method);
    const action = 'Run `codex` interactively once and choose "Trust all and continue" at "Hooks need review" (or approve the swarm hooks in /hooks).';
    const status = run("status");
    expect(status).toContain(`\nno swarm hook reported:\n  local/another\n  local/subject\n${action}\n`);
    expect(status.split(action)).toHaveLength(2);
    const list = run("list");
    for (const name of ["subject", "another"]) expect(list).toMatch(new RegExp(`local/${name} .*no swarm hook reported`));
    expect(list).not.toContain(action);
  });

  test("a rendered prompt before the shim counts even without an activity row", async () => {
    const broker = await start();
    await hookRpc(
      broker,
      ["codex"],
      { hook_event_name: "UserPromptSubmit", session_id: "one", prompt: "go", cwd: broker.target.home },
      { ...broker.target.env, CODEX_THREAD_ID: "one", SCP_SESSION: "subject", SCP_NAME: "subject" },
    );
    const subject = await broker.agent("subject", "codex", {}, { ...claim(), harness_session: "one" });
    expect(await subject.request(method)).toEqual({});
    expect(await row(subject, subject.id)).not.toHaveProperty("hook_note");
    expect((await subject.request("snapshot")).activity).toEqual([]);
  });

  test("tool and event receipts survive a broker restart independently", async () => {
    const broker = await start();
    const quiet = await broker.agent("quiet", "codex", {}, { process: harnessKey(), session: "env:quiet" });
    const subject = await broker.agent("subject", "codex", {}, claim());
    expect(await quiet.request(method)).toEqual(marked);
    const hook = await broker.hook({ ...claim(), harness_session: "one" });
    await hook.request("event", { kind: "session_start", session_id: "one" });
    const human = await broker.human();
    const { agents } = await human.request<{ agents: { id: string; harness_session: string | null }[] }>("agents");
    expect(agents.find((e) => e.id === subject.id)?.harness_session).toBe("one");
    expect(agents.find((e) => e.id === quiet.id)?.harness_session).toBeNull();
    expect((await human.request("snapshot")).activity).toEqual([expect.objectContaining({ endpoint: subject.address, kind: "session_start" })]);
    await broker.restart();
    for (const agent of [quiet, subject]) {
      const resumed = await broker.wire();
      expect((await resumed.hello({ resume: agent.hello.token })).endpoint?.id).toBe(agent.id);
      if (agent === quiet) expect(await row(resumed, agent.id, "snapshot")).toMatchObject(marked);
      else {
        expect(await resumed.request(method)).toEqual({});
        expect(await row(resumed, agent.id)).not.toHaveProperty("hook_note");
      }
    }
  });

  test("a restarted shim with its launch thread honors the hook's new thread", async () => {
    const broker = await start();
    const identity = { ...claim(), harness_session: "one" };
    const subject = await broker.agent("subject", "codex", {}, identity);
    expect(await subject.request(method)).toEqual(marked);
    const first = await broker.hook(identity);
    await first.request("event", { kind: "session_end", session_id: "one" });
    const second = await broker.hook({ ...identity, harness_session: "two" });
    await second.request("event", { kind: "session_start", session_id: "two" });
    await broker.restart();
    const shim = await broker.wire();
    const { session, process, harness_session } = identity;
    expect((await shim.hello({ resume: subject.hello.token, session, process, harness_session, instance: "shim" })).endpoint?.id).toBe(subject.id);
    expect(await shim.request(method)).toEqual({});
    expect(await row(shim, subject.id)).not.toHaveProperty("hook_note");
    const current = await broker.hook({ ...identity, harness_session: "two" });
    await current.request("event", { kind: "session_end", session_id: "two" });
    expect(await refusal(shim.request(method))).toBe("unauthorized");
  });

  test("the first owning hook replaces the shim's unconfirmed launch thread after restart", async () => {
    const broker = await start();
    const identity = { ...claim(), harness_session: "launch" };
    const subject = await broker.agent("subject", "codex", {}, identity);
    const prior = await broker.hook(identity);
    await prior.request("event", { kind: "session_end", session_id: "launch" });
    await broker.restart();
    const shim = await broker.wire();
    const { session, process, harness_session } = identity;
    expect((await shim.hello({ resume: subject.hello.token, session, process, harness_session, instance: "shim" })).endpoint?.id).toBe(subject.id);
    expect(await shim.request(method)).toEqual(marked);
    const current = await broker.hook({ ...identity, harness_session: "current" });
    await current.request("prompted", { session_id: "current" });
    expect(await shim.request(method)).toEqual({});
    expect(await row(shim, subject.id)).not.toHaveProperty("hook_note");
    await current.request("event", { kind: "session_end", session_id: "current" });
    expect(await refusal(shim.request(method))).toBe("unauthorized");
  });

  test("only the hook taking over a dead process can report on the new generation", async () => {
    const broker = await start();
    const identity = claim();
    const subject = await broker.agent("subject", "codex", {}, { ...identity, process: "pid:2147483647:old" });
    const stale = await broker.hook(identity);
    const taking = await broker.hook(identity);
    expect(stale.hello.endpoint?.id).toBe(subject.id);
    expect(taking.hello.endpoint?.id).toBe(subject.id);
    expect(await subject.request(method)).toEqual(marked);
    await taking.request("event", { kind: "tool", session_id: "current" });
    expect(await refusal(subject.request(method))).toBe("unauthorized");
    const shim = await broker.wire();
    expect((await shim.hello({ resume: subject.hello.token, session: identity.session, process: identity.process })).endpoint?.id).toBe(subject.id);
    expect(await shim.request(method)).toEqual({});
    const end = { kind: "session_end", session_id: "current" };
    await stale.request("event", end);
    expect(await shim.request(method)).toEqual({});
    await taking.request("event", end);
    expect(await refusal(shim.request(method))).toBe("unauthorized");
  });

  test("a session changed by another broker cannot inherit the prior tool report", async () => {
    const broker = await start();
    const subject = await broker.agent("subject", "codex", {}, claim());
    expect(await subject.request(method)).toEqual(marked);
    await broker.target.stop();
    await broker.closeWires();
    const db = new Database(join(broker.target.dir, "relay.db"), { readwrite: true });
    try {
      db.query("UPDATE endpoints SET session = ?, session_key = ? WHERE id = ?").run("env:next", "env:next", subject.id);
    } finally {
      db.close();
    }
    await broker.target.start();
    const resumed = await broker.wire();
    expect((await resumed.hello({ resume: subject.hello.token, process: harnessKey(), session: "env:next" })).endpoint?.id).toBe(subject.id);
    expect(await row(resumed, subject.id)).not.toHaveProperty("hook_note");
    expect(await resumed.request(method)).toEqual(marked);
  });

  test("a released client stays unmarked through ordinary traffic and long idle", async () => {
    const broker = await start();
    const subject = await broker.agent("subject", "codex", { capabilities: [] }, claim());
    await subject.request("status", { state: "working" });
    await subject.request("whoami");
    await subject.request("inbox");
    expect(await row(subject, subject.id)).not.toHaveProperty("hook_note");
    await broker.target.stop();
    await broker.closeWires();
    const db = new Database(join(broker.target.dir, "relay.db"), { readwrite: true });
    try {
      db.query("UPDATE endpoints SET last_seen = ? WHERE id = ?").run(Date.now() - 3 * 86400_000, subject.id);
    } finally {
      db.close();
    }
    await broker.target.start();
    const idle = await row(await broker.human(), subject.id);
    expect(idle?.presence).toBe("idle");
    expect(idle).not.toHaveProperty("hook_note");
  });

  test("reusing an endpoint starts with neither receipt and ignores the prior hook", async () => {
    const broker = await start();
    const old = await broker.agent("subject", "codex", {}, claim());
    const hook = await broker.hook(claim());
    await hook.request("prompted");
    expect(await old.request(method)).toEqual({});
    await old.request("leave");
    await old.close();
    const fresh = await broker.agent("subject", "codex", {}, { process: harnessKey(), session: "env:fresh" });
    expect(fresh.id).toBe(old.id);
    expect(await row(fresh, fresh.id)).not.toHaveProperty("hook_note");
    expect(await fresh.request(method)).toEqual(marked);
    expect(hook.closed).toBe(false);
    expect(await hook.request("prompted")).toMatchObject({ prompted: true });
    expect(await row(fresh, fresh.id)).toMatchObject(marked);
    const own = await broker.hook({ ...claim(), session: "env:fresh" });
    await own.request("event", { kind: "tool", session_id: "fresh" });
    expect(await row(fresh, fresh.id, "snapshot")).not.toHaveProperty("hook_note");
  });

  test("child activity and a non-hook connection cannot clear a mark, and sibling threads cannot replace a confirmed hook", async () => {
    const broker = await start();
    const identity = { ...claim(), harness_session: "one" };
    const subject = await broker.agent("subject", "codex", {}, identity);
    await subject.request(method);
    await subject.request("prompted");
    const own = await broker.hook(identity);
    await own.request("prompted", { session_id: "two" });
    await own.request("event", { kind: "tool", agent: "child" });
    await own.request("event", { kind: "tool", session_id: "two" });
    expect(await row(subject, subject.id)).toMatchObject(marked);
    await own.request("prompted");
    expect(await subject.request(method)).toEqual({});
    const sibling = await broker.hook({ ...identity, harness_session: "two" });
    await sibling.request("prompted");
    await sibling.request("event", { kind: "session_end", session_id: "two" });
    expect(await subject.request(method)).toEqual({});
    await own.request("event", { kind: "session_end", session_id: "one" });
    expect(await row(subject, subject.id)).not.toHaveProperty("hook_note");
    expect(await refusal(subject.request(method))).toBe("unauthorized");
    expect(await refusal(subject.request(method, { endpoint: subject.id }, { unchecked: true }))).toBe("unauthorized");
  });

  test("the broker accepts only a binding's own report and marks neither pi nor claude-code", async () => {
    const broker = await start();
    const subject = await broker.agent("subject", "codex", {}, claim());
    const other = await broker.agent("other", "pi");
    for (const reader of [await broker.human(), await broker.observer(), await broker.hook(claim())]) {
      expect(await refusal(reader.request(method))).toBe("unauthorized");
    }
    expect(await refusal(subject.request(method, { endpoint: other.id }, { unchecked: true }))).toBe("invalid_params");
    for (const unsupported of [other, await broker.agent("claude", "claude-code")]) {
      expect(await unsupported.request(method)).toEqual({});
      expect(await row(unsupported, unsupported.id)).not.toHaveProperty("hook_note");
    }
    expect(await row(subject, subject.id)).not.toHaveProperty("hook_note");
  });

  test("only a full binding can be marked, and a bare hook of that pid clears it", async () => {
    const broker = await start();
    const bare = `pid:${process.pid}`;
    const weak = await broker.agent("weak", "codex", {}, { process: bare, session: "env:weak" });
    expect(await weak.request(method)).toEqual({});
    expect(await row(weak, weak.id)).not.toHaveProperty("hook_note");
    const subject = await broker.agent("subject", "codex", {}, claim());
    expect(await subject.request(method)).toEqual(marked);
    const hook = await broker.hook({ ...claim(), process: bare });
    await hook.request("prompted");
    expect(await row(subject, subject.id)).not.toHaveProperty("hook_note");
  });
});
