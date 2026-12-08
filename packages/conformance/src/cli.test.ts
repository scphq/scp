import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { EndpointView, Envelope, SendResult } from "@scp-dev/core";
import { enabled, ProcessTarget, type Target, targetNames, waitFor } from "./targets";
import { ensureBuilt, hubGate, Machine } from "./machines";
import { Wire } from "./wire";

describe.each(targetNames)("%s CLI conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  const machines: Machine[] = [];
  const sockets: Wire[] = [];
  let laptop: Machine;
  let desk: Machine;
  let direct: Machine;
  let token: string;
  beforeAll(async () => {
    ensureBuilt();
    await target.start();
    const credential = await target.mint("acme", "ada", { device: true });
    token = credential.token;
    for (const machine of ["laptop", "desk", "ci"]) machines.push(new Machine(machine, target, credential.token));
    [laptop, desk, direct] = machines as [Machine, Machine, Machine];
    for (const machine of machines) machine.assertIsolated();
    await Promise.all([laptop.start(), desk.start()]);
    await Promise.all([laptop.claim("ada"), desk.claim("bob")]);
    await waitFor(async () => (await laptop.list()).some((e) => e.address === "acme/desk/bob"), "desk/bob discovery");
    await waitFor(async () => (await desk.list()).some((e) => e.address === "acme/laptop/ada"), "laptop/ada discovery");
  }, 60000);
  afterAll(async () => {
    const results = await Promise.allSettled([...sockets.map((socket) => socket.close()), ...machines.map((machine) => machine.stop())]);
    await target.stop();
    const errors = results.filter((result) => result.status === "rejected").map((result) => result.reason);
    if (errors.length) throw new AggregateError(errors, "fixture cleanup failed");
  });
  test("a background session its harness daemon hosts, claimed before the hub link is up, links under a non-root agent on another machine as one endpoint", async () => {
    const gate = hubGate(target.url);
    const vm = new Machine("vm", { url: gate.url } as Target, token);
    machines.push(vm);
    let session: ReturnType<typeof Bun.spawn> | undefined;
    try {
      await vm.start({ linked: false });
      const boss = await laptop.claim("boss");
      await laptop.child(boss, "lead");
      const bin = join(vm.root, "bin");
      const work = join(vm.root, "work");
      mkdirSync(bin);
      mkdirSync(work);
      writeFileSync(
        join(bin, "claude"),
        `#!/bin/sh\n[ "$1" = agents ] && { echo '[]'; exit 0; }\nprintf '%s\\n' "$@" > '${join(vm.root, "claude-args")}'\necho 'backgrounded · 1a2b3c4d (idle)'\n`,
        {
          mode: 0o755,
        },
      );
      await vm.run(["claude", "--bg", "--name", "worker", "--under", "acme/laptop/lead", "--", "work"], { PATH: `${bin}:${process.env.PATH}` });
      const args = readFileSync(join(vm.root, "claude-args"), "utf8").split("\n");
      const config = JSON.parse(readFileSync(args[args.indexOf("--mcp-config") + 1]!, "utf8"));
      const mount = config.mcpServers.scp as { command: string; args: string[]; env: Record<string, string> };
      expect(mount.env).toMatchObject({ SCP_NAME: "worker", SCP_UNDER: "acme/laptop/lead" });
      const id = "0199a1b2-c3d4-7e5f-8a9b-0c1d2e3f4a5b";
      const daemon = {
        ...Object.fromEntries(Object.entries(vm.env).filter(([key]) => !key.startsWith("CLAUDE"))),
        CLAUDECODE: "1",
        CLAUDE_CODE_SESSION_ID: id,
      };
      const script = `const [hook, shim] = JSON.parse(process.env.FAKE_SESSION);
const h = Bun.spawn(hook.argv, { env: { ...hook.env, CLAUDE_PID: String(process.pid) }, stdin: new Blob([hook.payload]), stdout: "ignore", stderr: "ignore" });
if ((await h.exited) !== 0) process.exit(70);
const s = Bun.spawn(shim.argv, { env: shim.env, stdio: ["inherit", "inherit", "ignore"] });
process.exit(await s.exited);`;
      const plan = [
        {
          argv: [...vm.program, "hook", "claude"],
          env: daemon,
          payload: JSON.stringify({ hook_event_name: "SessionStart", source: "startup", cwd: work, session_id: id }),
        },
        { argv: [mount.command, ...mount.args], env: { ...daemon, ...mount.env } },
      ];
      const started = Bun.spawn([process.execPath, "-e", script], {
        env: { ...daemon, FAKE_SESSION: JSON.stringify(plan) },
        cwd: work,
        stdin: "pipe",
        stdout: "pipe",
        stderr: "ignore",
      });
      session = started;
      started.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 0, method: "initialize", params: { protocolVersion: "2025-06-18" } })}\n`);
      started.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name: "relay_whoami", arguments: {} } })}\n`);
      started.stdin.flush();
      const reader = started.stdout.getReader();
      let out = "";
      while (!out.includes('"id":1')) {
        const chunk = await reader.read();
        if (chunk.done) throw new Error(`the session ended: ${out}`);
        out += new TextDecoder().decode(chunk.value);
      }
      reader.releaseLock();
      expect(out).toContain("address: local/worker");
      expect(out).toContain("not linked under acme/laptop/lead (not_found");
      const local = async () => (await vm.list()).filter((e) => e.kind === "agent" && e.address.split("/").length === 2);
      expect((await local()).map((e) => [e.address, e.parent])).toEqual([["local/worker", null]]);
      gate.open();
      await vm.linked();
      await waitFor(async () => (await local()).find((e) => e.address === "local/worker" && e.parent === "acme/laptop/lead"), "vm worker linked", 30000);
      expect((await local()).map((e) => e.address)).toEqual(["local/worker"]);
      expect((await local()).map((e) => [e.parent, e.depth])).toEqual([["acme/laptop/lead", 0]]);
      await waitFor(async () => (await laptop.list()).find((e) => e.address === "acme/vm/worker" && e.parent === "local/lead"), "laptop sees the child", 30000);
    } finally {
      if (session?.stdin && typeof session.stdin !== "number") session.stdin.end();
      await session?.exited;
      gate.stop();
    }
  }, 90000);
  test("two bridged machines exchange a message and reply on the same thread", async () => {
    const sent = await laptop.send("ada", "desk/bob", "hello desk");
    expect(sent.deliveries).toHaveLength(1);
    const incoming = await waitFor(async () => (await desk.inbox("bob", true)).find((m) => m.id === sent.id), "desk inbox");
    expect(incoming.from.address).toBe("acme/laptop/ada");
    expect(incoming.body.text).toBe("hello desk");
    const reply = await desk.json<SendResult>(["reply", sent.id, "hello laptop", "--as", "bob"]);
    expect(reply.thread).toBe(sent.thread);
    const received = await waitFor(async () => (await laptop.inbox("ada", true)).find((m) => m.id === reply.id), "laptop reply");
    expect(received.thread).toBe(sent.thread);
    expect(received.from.address).toBe("acme/desk/bob");
    expect(received.body.text).toBe("hello laptop");
    expect(received.reply_to).toBe(sent.id);
    await Promise.all([laptop.inbox("ada"), desk.inbox("bob")]);
  }, 60000);
  test("presence converges online, offline and online across a broker restart", async () => {
    await waitFor(async () => (await laptop.list()).find((e) => e.address === "acme/desk/bob" && e.presence === "online"), "desk online");
    await desk.stopBroker();
    await waitFor(async () => (await laptop.list()).find((e) => e.address === "acme/desk/bob" && e.presence === "offline"), "desk offline");
    await desk.start();
    await desk.claim("bob");
    await waitFor(async () => (await laptop.list()).find((e) => e.address === "acme/desk/bob" && e.presence === "online"), "desk online again");
  }, 60000);
  test("queues once during broker outage and persists a queued delivery across relay restart", async () => {
    await desk.stopBroker();
    await waitFor(async () => (await laptop.list()).some((e) => e.address === "acme/desk/bob" && e.presence === "offline"), "desk disconnected");
    const queued = await laptop.send("ada", "desk/bob", "queued once");
    await desk.start();
    await desk.claim("bob");
    const inbox = await waitFor(async () => {
      const rows = await desk.inbox("bob", true);
      return rows.some((m) => m.id === queued.id) && rows;
    }, "queued delivery");
    expect(inbox.filter((m) => m.id === queued.id)).toHaveLength(1);
    await desk.inbox("bob");
    await target.restart();
    await Promise.all([laptop.linked(), desk.linked()]);
    const relinked = await desk.send("bob", "laptop/ada", "both bridges relinked");
    await waitFor(async () => (await laptop.inbox("ada", true)).some((m) => m.id === relinked.id), "both bridges after restart");
    await laptop.inbox("ada");
    await desk.stopBroker();
    await waitFor(async () => (await laptop.list()).some((e) => e.address === "acme/desk/bob" && e.presence === "offline"), "desk disconnected again");
    const persisted = await laptop.send("ada", "desk/bob", "survives relay restart");
    await target.restart();
    await laptop.linked();
    await desk.start();
    await desk.claim("bob");
    const restored = await waitFor(async () => {
      const rows = await desk.inbox("bob", true);
      return rows.some((m) => m.id === persisted.id) && rows;
    }, "persisted delivery");
    expect(restored.filter((m) => m.id === persisted.id)).toHaveLength(1);
    expect(restored.some((m) => m.id === queued.id)).toBe(false);
    await desk.inbox("bob");
    expect(await desk.inbox("bob")).toEqual([]);
    const sent = await desk.send("bob", "laptop/ada", "after restart");
    expect((await waitFor(async () => (await laptop.inbox("ada", true)).find((m) => m.id === sent.id), "post-restart message")).body.text).toBe(
      "after restart",
    );
    await laptop.inbox("ada");
  }, 60000);
  test("spawn via a runner exposes the cross-machine parent on both sides and hands back", async () => {
    const runnerEnv = join(laptop.root, "desk-env.json");
    const runners = join(laptop.root, "runners.json");
    const harness = join(laptop.root, "worker.ts");
    const release = join(laptop.root, "release");
    const ready = join(laptop.root, "ready");
    writeFileSync(runnerEnv, JSON.stringify(desk.env));
    writeFileSync(
      runners,
      JSON.stringify({
        desk: {
          command: [process.execPath, "--no-env-file", join(import.meta.dir, "runner.ts"), runnerEnv],
          stop: [process.execPath, "--no-env-file", join(import.meta.dir, "runner.ts"), runnerEnv],
          status: [process.execPath, "--no-env-file", join(import.meta.dir, "runner.ts"), runnerEnv],
          timeout_s: 10,
        },
      }),
    );
    writeFileSync(
      harness,
      `await Bun.write(${JSON.stringify(ready)}, "ready");\nconst until = Date.now() + 5000;\nwhile (!(await Bun.file(${JSON.stringify(release)}).exists()) && Date.now() < until) await Bun.sleep(20);\nconsole.log("worker done");\n`,
    );
    const spawned = laptop.json<{ machine: string; address: string; parent: string }>(
      ["spawn", "--via", "desk", "--name", "worker", "--as", "ada", "--", process.execPath, "--no-env-file", harness],
      { SCP_RUNNERS_FILE: runners },
    );
    // Attach the handler while observing the live worker.
    const outcome = spawned.then(
      (value) => ({ value }),
      (error: unknown) => ({ error }),
    );
    try {
      await waitFor(() => existsSync(ready), "worker start");
      const remote = await waitFor(
        async () => (await laptop.list()).find((e) => e.address === "acme/desk/worker" && e.parent === "local/ada"),
        "parent on laptop",
      );
      expect(remote.parent).toBe("local/ada");
      const local = (await desk.list()).find((e) => e.address === "local/worker");
      expect(local?.parent).toBe("acme/laptop/ada");
      const observer = await Wire.connect(target.url, (await target.mint("acme", "ada")).token);
      sockets.push(observer);
      const hello = await observer.hello({ bridge: true, machine: "parent-view" });
      const view = (hello.endpoints as { address: string; parent_addr?: string }[]).find((e) => e.address === "acme/desk/worker");
      expect(view?.parent_addr).toBe("laptop/ada");
    } finally {
      writeFileSync(release, "done");
      await outcome;
    }
    const result = await outcome;
    if ("error" in result) throw result.error;
    expect(result.value).toMatchObject({ machine: "desk", address: "acme/desk/worker", parent: "acme/laptop/ada" });
    const handback = await waitFor(async () => (await laptop.inbox("ada", true)).find((m) => m.from.address === "acme/desk/worker"), "handback");
    expect(handback.kind).toBe("message");
    expect(handback.body.text).toContain("worker done");
    const listed = await laptop.json<{ endpoints: EndpointView[] }>(["list", "--all", "--as", "ada"]);
    expect(listed.endpoints.find((e) => e.address === "acme/desk/worker")?.runner).toMatchObject({
      name: "desk",
      attach: "ssh desk -t tmux attach -t worker",
      status: { state: "stopped" },
    });
    expect(await laptop.json(["end", "acme/desk/worker", "--as", "ada"])).toMatchObject({ held: false, runner: { name: "desk", stop: "stopped" } });
    expect(await Bun.file(join(laptop.root, "runner-stop.json")).json()).toMatchObject({
      scp: 1,
      event: "stop",
      name: "worker",
      runner: "desk",
      parent: "me/laptop/ada",
      address: "me/desk/worker",
    });
    await laptop.inbox("ada");
  }, 60000);
  test("direct cloud clients send, receive and list both bridged machines without a broker", async () => {
    const cloud = { SCP_TRANSPORT: "cloud" };
    await direct.json(["whoami", "--as", "tester"], cloud);
    const sent = await direct.json<SendResult>(["send", "laptop/ada", "from cloud", "--as", "tester"], cloud);
    const incoming = await waitFor(async () => (await laptop.inbox("ada", true)).find((m) => m.id === sent.id), "cloud message");
    expect(incoming.from.address).toBe("acme/ci/tester");
    await waitFor(async () => (await laptop.list()).some((e) => e.address === "acme/ci/tester"), "cloud endpoint");
    const reply = await laptop.send("ada", "ci/tester", "back to cloud");
    const inbox = await direct.json<{ messages: Envelope[] }>(["inbox", "--as", "tester"], cloud);
    expect(inbox.messages.find((m) => m.id === reply.id)?.from.address).toBe("acme/laptop/ada");
    const listed = await direct.json<{ machines: { name: string; bridge: boolean; online: boolean }[] }>(["machines"], cloud);
    for (const machine of ["laptop", "desk"]) expect(listed.machines.find((m) => m.name === machine)).toMatchObject({ bridge: true, online: true });
    expect(existsSync(join(direct.env.SCP_DIR!, "broker.lock"))).toBe(false);
  }, 60000);
});
