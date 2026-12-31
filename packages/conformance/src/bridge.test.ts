import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { existsSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { RelayClient, socketPath } from "@scp-dev/broker";
import { machineBrokers, swarmBinary } from "./environment";
import { ensureBuilt, Machine } from "./machines";
import { enabled, ProcessTarget, type Target, targetNames, waitFor } from "./targets";
import { BrokerWire, type View, WireError } from "./broker/wire";
import { Wire } from "./wire";

type BrokerStatus = {
  enabled: boolean;
  machine?: string;
  url?: string;
  connected?: boolean;
  state?: string;
  rollout?: { id: string; since: string } | null;
  last_error?: string | null;
  since?: string;
};
type CloudStatus = { file: string; config: { bridge: true; machine: string; url: string } | null; config_error?: string; broker: BrokerStatus };

const ISO = /^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}\.\d{3}Z$/;

describe.each(targetNames)("%s hub bridge lifecycle", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  const machines: Machine[] = [];
  const sockets: Wire[] = [];
  let token: string;
  let origin: string;
  let desk: Machine;
  const machine = (machineName: string) => {
    const made = new Machine(machineName, target, token);
    machines.push(made);
    return made;
  };
  const status = (m: Machine) => m.json<CloudStatus>(["cloud", "status"]);
  const restarted = async (m: Machine, pid: number) => {
    await waitFor(() => m.exited, `${m.name} broker exit`);
    const view = await waitFor(async () => {
      const shown = await status(m);
      return shown.broker.connected && shown;
    }, `${m.name} fresh link`);
    const fresh = await m.brokerPid();
    expect(fresh).not.toBe(pid);
    if (m.native && swarmBinary)
      expect(
        Bun.spawnSync(["ps", "-o", "comm=", "-p", String(fresh)])
          .stdout.toString()
          .trim(),
      ).toEndWith("swarm");
    return view;
  };
  beforeAll(async () => {
    ensureBuilt();
    await target.start();
    token = (await target.mint("acme", "ada", { device: true })).token;
    origin = new URL(target.url).origin;
    desk = machine("desk");
    await desk.start();
    await desk.claim("bob");
  }, 900_000);
  afterAll(async () => {
    const results = await Promise.allSettled([...sockets.map((socket) => socket.close()), ...machines.map((m) => m.stop())]);
    await target.stop();
    const errors = results.filter((result) => result.status === "rejected").map((result) => result.reason);
    if (errors.length) throw new AggregateError(errors, "fixture cleanup failed");
  });

  test("a broker keeps each proxy row's id when another machine swaps two handles in one delta", async () => {
    const alpha = await Wire.connect(target.url, token);
    sockets.push(alpha);
    await alpha.hello({ machine: "alpha", bridge: true });
    const mirrored = (handle: string, title: string, was?: string) => ({
      address: `local/${handle}`,
      kind: "agent",
      harness: "cli",
      presence: "online",
      tree: handle,
      parent_ep: null,
      depth: 0,
      title,
      ...(was ? { was } : {}),
    });
    await alpha.result("mirror", { endpoints: [mirrored("x", "X"), mirrored("y", "Y")], full: true });
    type Proxy = { id: string; address: string; title: string | null };
    const proxy = (rows: Proxy[], handle: string) => rows.find((row) => row.address.endsWith(`/alpha/${handle}`));
    const rows = async () => (await desk.list()) as unknown as Proxy[];
    const before = await waitFor(async () => {
      const listed = await rows();
      return proxy(listed, "x") && proxy(listed, "y") && listed;
    }, "proxy rows");
    const [x, y] = [proxy(before, "x")!, proxy(before, "y")!];
    await alpha.result("mirror", { endpoints: [mirrored("y", "X", "x"), mirrored("x", "Y", "y")], full: false });
    const after = await waitFor(async () => {
      const listed = await rows();
      return proxy(listed, "y")?.title === "X" && proxy(listed, "x")?.title === "Y" && listed;
    }, "swapped proxy rows");
    expect(proxy(after, "y")).toMatchObject({ id: x.id, title: "X" });
    expect(proxy(after, "x")).toMatchObject({ id: y.id, title: "Y" });
  });

  test("agent search and send candidates include only reachable mirrors on another machine", async () => {
    const one = machine("studio");
    const two = machine("lab");
    await one.start();
    await two.start();
    const check = async (from: Machine, remote: Machine, query: string) => {
      const address = `acme/${remote.name}/editor`;
      const title = `Catalog ${query}`;
      const hidden = await remote.claim("private");
      await hidden.request("rules_set", { in: [] });
      await hidden.request("title", { text: `Private ${query}` });
      const editor = await remote.claim("editor");
      await editor.request("title", { text: title });
      const terminal = await RelayClient.connect(socketPath(from.env.SCP_DIR!));
      try {
        await terminal.hello({ human: true, tty: true });
        await waitFor(async () => {
          const { endpoints } = await terminal.request<{ endpoints: View[] }>("list", { kind: "agent" });
          return (
            endpoints.some((row) => row.address === address && row.title === title && row.presence === "online") &&
            endpoints.some((row) => row.address === `acme/${remote.name}/private` && row.title === `Private ${query}`)
          );
        }, `both titles mirrored on ${from.name}`);
      } finally {
        terminal.close();
      }

      const caller = await BrokerWire.connect(socketPath(from.env.SCP_DIR!));
      try {
        await caller.hello({ claim: { handle: "caller", harness: "cli" }, capabilities: ["local_addresses", "agent_search"] });
        const { endpoints, ...counts } = await caller.request<{ endpoints: View[]; omitted: number }>("list", { kind: "agent", query });
        expect(endpoints.map((row) => [row.address, row.presence, row.title])).toEqual([[address, "online", title]]);
        expect(counts).toEqual({ omitted: 0 });
        const to = `${remote.name}/${query}`;
        expect((await caller.call("send", { to, body: "hello" })).error).toEqual({
          code: -32000,
          message: [
            `no endpoint ${to} that you can reach (swarm peers lists who you may message)`,
            "Possible matches (titles are agent-written)",
            `  ${address}  "${title}"`,
          ].join("\n"),
          data: { code: "not_found", candidates: [{ address, title }] },
        });
      } finally {
        await caller.close();
      }
    };
    await check(one, two, "orchid");
    await check(two, one, "violet");
  }, 60000);

  test("an agent that admits one machine by name is reached from that machine alone", async () => {
    const one = machine("north");
    const two = machine("south");
    await one.start();
    await two.start();
    const send = (client: RelayClient, to: string) =>
      client.request("send", { to, body: "hello" }).then(
        () => "sent",
        (error: { code: string }) => error.code,
      );
    const check = async (from: Machine, remote: Machine) => {
      const guest = await remote.claim("guest");
      await guest.request("rules_set", { in: [`machine:${from.name}`] });
      const home = await remote.claim("home");
      await home.request("rules_set", { in: [`machine:${remote.name}`] });
      const caller = await from.claim("caller");
      const neighbour = await remote.claim("neighbour");
      const terminal = await RelayClient.connect(socketPath(from.env.SCP_DIR!));
      try {
        await terminal.hello({ human: true, tty: true });
        const verdict = (handle: string) =>
          terminal.request<{ allowed: boolean }>("why", { from: "caller", to: `acme/${remote.name}/${handle}` }).then(
            (why) => why.allowed,
            () => undefined,
          );
        await waitFor(async () => (await verdict("guest")) === true && (await verdict("home")) === false, `both rules on ${from.name}`);
      } finally {
        terminal.close();
      }
      expect(await send(caller, `acme/${remote.name}/guest`)).toBe("sent");
      await waitFor(async () => (await guest.request<{ messages: unknown[] }>("inbox", {})).messages.length === 1, `the message on ${remote.name}`);
      expect(await send(caller, `acme/${remote.name}/home`)).toBe("not_found");
      expect(await send(neighbour, "home")).toBe("sent");
      expect(await send(neighbour, "guest")).toBe("not_found");
    };
    await check(one, two);
    await check(two, one);
  }, 60000);

  test("a policy that names one other machine lets its agents message that machine alone", async () => {
    const [one, two, three] = [machine("ash"), machine("birch"), machine("cedar")];
    for (const m of [one, two, three]) await m.start();
    const caller = await one.claim("caller");
    await one.claim("neighbour");
    const guests = [await two.claim("guest"), await three.claim("guest")];
    const others = ["/birch/guest", "/cedar/guest", "/neighbour"];
    const seen = async () => {
      const { endpoints } = await caller.request<{ endpoints: View[] }>("list", {});
      return others.filter((name) => endpoints.some((e) => e.address.endsWith(name)));
    };
    await waitFor(async () => (await seen()).length === others.length, "every agent on ash");
    writeFileSync(join(one.env.XDG_CONFIG_HOME!, "scp", "policy.json"), JSON.stringify({ rules: [{ match: "ep:caller", send_to: ["machine:birch"] }] }));
    const send = (to: string) =>
      caller.request("send", { to, body: "hello" }).then(
        () => "sent",
        (error: { code: string }) => error.code,
      );
    expect(await send("acme/birch/guest")).toBe("sent");
    expect(await send("acme/cedar/guest")).toBe("policy_refused");
    expect(await send("neighbour")).toBe("policy_refused");
    expect(await seen()).toEqual(["/birch/guest"]);
    const mail = (client: RelayClient) => client.request<{ messages: unknown[] }>("inbox", {}).then((inbox) => inbox.messages.length);
    await waitFor(async () => (await mail(guests[0]!)) === 1, "the message on birch");
    expect(await mail(guests[1]!)).toBe(0);
  }, 60000);

  test("cloud status shows a linked broker's link in one shape", async () => {
    const m = machine("laptop");
    await m.start();
    const view = await status(m);
    expect(view.file).toBe(join(m.env.XDG_CONFIG_HOME!, "scp", "cloud.json"));
    expect(view.config).toEqual({ bridge: true, machine: "laptop", url: origin });
    expect(Object.keys(view.broker).sort()).toEqual(["account", "connected", "enabled", "last_error", "machine", "rollout", "since", "state", "url"]);
    expect(view.broker).toMatchObject({ enabled: true, machine: "laptop", url: origin, connected: true, state: "linked", rollout: null, last_error: null });
    expect(view.broker.since).toMatch(ISO);
    expect(Date.parse(view.broker.since!)).toBeLessThanOrEqual(Date.now());
  }, 60000);

  test.skipIf(name === "hosted")(
    "across a graceful hub restart a broker shows updating, keeps sends, links again on its own and sends them in order",
    async () => {
      const laptop = machine("roller");
      await laptop.start();
      await laptop.claim("ada");
      await waitFor(async () => (await laptop.list()).some((e) => e.address === "acme/desk/bob"), "desk/bob on the laptop");
      const before = (await (await fetch(`${target.url}/v1/rollout`)).json()) as { id: string };

      await target.halt();
      const waiting = await waitFor(async () => {
        const shown = await status(laptop);
        return shown.broker.state === "updating" && shown;
      }, "the laptop updating");
      expect(waiting.broker).toMatchObject({ connected: false, last_error: null, rollout: { id: before.id } });
      const first = await laptop.send("ada", "desk/bob", "kept while the hub restarts");
      const second = await laptop.send("ada", "desk/bob", "kept second");
      expect(first).toMatchObject({ queued: true, deliveries: [] });
      expect(second.queued).toBe(true);
      expect((await status(laptop)).broker.state).toBe("updating");

      await target.resume();
      await waitFor(async () => (await status(laptop)).broker.connected, "the laptop linked again", 30000);
      const got = await waitFor(
        async () => {
          const inbox = await desk.inbox("bob", true);
          const kept = inbox.filter((m) => m.body.text.startsWith("kept"));
          return kept.length === 2 && kept;
        },
        "both kept messages on the desk",
        30000,
      );
      expect(got.map((m) => m.body.text)).toEqual(["kept while the hub restarts", "kept second"]);
      expect(got.map((m) => m.thread)).toEqual([first.thread, second.thread]);
      await desk.inbox("bob");
      expect((await status(laptop)).broker).toMatchObject({ state: "linked", rollout: null });
    },
    90000,
  );

  test("swarm login relinks a broker that had no credential in place", async () => {
    const m = machine("pad");
    delete m.env.SCP_TOKEN;
    await m.start({ linked: false });
    const down = await status(m);
    expect(down.broker).toMatchObject({
      enabled: true,
      machine: "pad",
      url: origin,
      connected: false,
      last_error: `no login for ${origin}: run swarm login, or set SCP_TOKEN; running local-only`,
    });
    expect(down.broker.since).toMatch(ISO);
    const pid = await m.brokerPid();
    await m.run(["login", "--token", token]);
    await m.linked();
    expect(await m.brokerPid()).toBe(pid);
    expect(m.exited).toBe(false);
    expect((await status(m)).broker.last_error).toBeNull();
  }, 60000);

  test("a replaced bridge yields to the live newer one, links again once it closes, and cloud enable takes the machine back at once", async () => {
    const m = machine("tab");
    m.env.SCP_BRIDGE_PARKED_MS = "300";
    await m.start();
    const pid = await m.brokerPid();
    const rival = await Wire.connect(target.url, token);
    sockets.push(rival);
    await rival.hello({ machine: "tab", bridge: true });
    const replaced = await waitFor(async () => {
      const broker = (await status(m)).broker;
      return !broker.connected && broker;
    }, "replaced bridge");
    expect(replaced.last_error).toStartWith("replaced: ");
    await Bun.sleep(1500);
    expect((await status(m)).broker).toMatchObject({ connected: false, last_error: replaced.last_error });
    expect(rival.closeCode).toBeUndefined();
    await rival.close();
    await m.linked();
    const second = await Wire.connect(target.url, token);
    sockets.push(second);
    await second.hello({ machine: "tab", bridge: true });
    await waitFor(async () => !(await status(m)).broker.connected, "replaced again");
    await m.run(["cloud", "enable", "--machine", "tab"]);
    await m.linked();
    await waitFor(() => second.closeCode === 4000, "the newer bridge replaced by cloud enable");
    expect(await m.brokerPid()).toBe(pid);
    expect(m.exited).toBe(false);
  }, 60000);

  test("cloud enable under another machine name restarts the broker and the fresh one links under it", async () => {
    const m = machine("old");
    await m.start();
    const pid = await m.brokerPid();
    await m.run(["cloud", "enable", "--machine", "renamed"], {}, 30000);
    const view = await restarted(m, pid);
    expect(view.config?.machine).toBe("renamed");
    expect(view.broker).toMatchObject({ enabled: true, machine: "renamed", url: origin, last_error: null });
  }, 60000);

  test("cloud.json that appears under a local-only broker restarts it on cloud enable", async () => {
    const m = machine("fresh");
    await m.start({ cloud: false });
    const local = await status(m);
    expect(local.config).toBeNull();
    expect(local.broker).toEqual({ enabled: false });
    const pid = await m.brokerPid();
    await m.run(["cloud", "enable", "--machine", "fresh"], {}, 30000);
    const view = await restarted(m, pid);
    expect(view.broker).toMatchObject({ enabled: true, machine: "fresh", url: origin });
  }, 60000);

  test("cloud disable keeps the running link, also across a relink, until the broker exits", async () => {
    const m = machine("kept");
    await m.start();
    const pid = await m.brokerPid();
    expect(await m.json<{ removed: boolean }>(["cloud", "disable"])).toMatchObject({ removed: true });
    const kept = await status(m);
    expect(kept.config).toBeNull();
    expect(kept.broker).toMatchObject({ enabled: true, machine: "kept", connected: true });
    await m.run(["login", "--token", token]);
    expect(await m.brokerPid()).toBe(pid);
    await m.linked();
    await m.claim("kim");
    await waitFor(async () => (await m.list()).some((e) => e.address === "acme/desk/bob"), "desk/bob on kept");
    const sent = await m.send("kim", "desk/bob", "still linked");
    await waitFor(async () => (await desk.inbox("bob", true)).some((e) => e.id === sent.id), "desk inbox");
    await desk.inbox("bob");
    await m.stopBroker();
    await m.start({ cloud: false });
    expect((await status(m)).broker).toEqual({ enabled: false });
  }, 60000);

  test("the org's objectives reach a bridged agent with their item event past its ordinary scopes, and its item topics subscribe through the hub", async () => {
    const one = machine("objone");
    const two = machine("objtwo");
    await one.start();
    await two.start();
    const ann = await one.claim("ann");
    const cal = await two.claim("cal");
    const human = await RelayClient.connect(socketPath(one.env.SCP_DIR!));
    await human.hello({ human: true, tty: true });
    await waitFor(async () => {
      const listed = (await desk.list()).map((e) => e.address);
      return listed.includes("acme/objone/ann") && listed.includes("acme/objtwo/cal");
    }, "both mirrors");
    await human.request("obj_space_create", { slug: "orgx", key: "ORGX", org: true });
    for (const principal of ["acme/objone/ann", "acme/objtwo/cal"]) await human.request("obj_space_member", { space: "acme/orgx", principal, role: "member" });
    const item = await human.request<{ id: string; short_id: string }>("obj_create", {
      space: "acme/orgx",
      kind: "issue",
      title: "work",
      agent: "acme/objtwo/cal",
    });
    const topic = `acme/#obj.orgx.${item.short_id.split("-")[1]}`;
    expect((await ann.request<{ subscribed: boolean }>("obj_get", { item: item.id })).subscribed).toBe(false);
    const subscribed = await ann.request<{ topic: string; replayed: number }>("subscribe", { topic, replay: true });
    expect(subscribed).toMatchObject({ topic });
    expect(subscribed.replayed).toBeGreaterThan(0);
    expect((await ann.request<{ subscribed: boolean }>("obj_get", { item: item.id })).subscribed).toBe(true);
    expect(await ann.request("mute", { topic, muted: true })).toEqual({ topic, muted: true });
    expect((await ann.request<{ subscribed: boolean }>("obj_get", { item: item.id })).subscribed).toBe(false);
    await cal.request("rules_set", { scope: "none" });
    await ann.request("obj_put", { type: "comment", item: item.id, body: "please look" });
    type Message = { kind: string; via?: string; obj?: { item: string; type: string } };
    const messages = await waitFor(async () => {
      const got = (await cal.request<{ messages: Message[] }>("inbox", {})).messages;
      return got.some((m) => m.obj?.type === "commented") && got;
    }, "the comment's status message");
    expect(messages.find((m) => m.obj?.type === "commented")).toMatchObject({ kind: "status", via: topic, obj: { item: item.id, type: "commented" } });
  }, 60000);

  test.skipIf(name !== "ts" && name !== "hosted")(
    "chat sources reject a transcript replaced between mirror and launch without a child",
    async () => {
      const kinds = new Set<boolean>();
      for (const suffix of machineBrokers === "mixed" ? ["a", "b"] : [""]) {
        const gate = bridgeGate(target.url, token);
        const worker = new Machine(`source${suffix}`, { url: gate.url } as Target, token);
        kinds.add(worker.native);
        const marker = join(worker.env.SCP_DIR!, "launched");
        worker.env.SCP_TEST_HOOKS = "1";
        worker.env.SCP_TEST_OBJ_CHAT_COMMAND = JSON.stringify(["sh", "-c", 'touch "$SCP_DIR/launched"; cat >/dev/null']);
        const human = await RelayClient.connect(socketPath(desk.env.SCP_DIR!));
        let agent: RelayClient | undefined;
        try {
          await human.hello({ human: true, tty: true });
          await worker.start();
          agent = await RelayClient.connect(socketPath(worker.env.SCP_DIR!));
          await agent.hello({ claim: { handle: "worker", harness: "codex", cwd: worker.root, exact: true } });
          const path = join(worker.root, "history.jsonl");
          writeFileSync(path, "old history\n");
          await agent.request("event", { kind: "tool", session_id: "history", transcript_path: path });
          expect(gate.sources).toBe(true);
          await waitFor(() => gate.reported, "the hub to accept the source report");
          const address = `acme/${worker.name}/worker`;
          await waitFor(async () => (await desk.list()).some((e) => e.address === address), "the worker mirror");
          const slug = `sources${suffix}`;
          await human.request("obj_space_create", { slug, key: slug.toUpperCase(), org: true });
          const space = `acme/${slug}`;
          await human.request("obj_space_member", { space, principal: address, role: "member" });
          const item = await human.request<{ id: string }>("obj_create", { space, kind: "issue", title: "work", agent: address });
          gate.pauseStart = true;
          const chat = await human.request<{ id: string }>("obj_chat_start", { item: item.id });
          const resume = await waitFor(() => gate.resume, "a held start");
          writeFileSync(`${path}.new`, "new history\n");
          renameSync(`${path}.new`, path);
          resume();
          const failed = await waitFor(async () => {
            const { chats } = await human.request<{ chats: { id: string; state: string; reason: string }[] }>("obj_chats", { item: item.id });
            return chats.find((c) => c.id === chat.id && c.state === "failed");
          }, "the broker's failure report");
          expect(failed.reason).toBe("chat source changed");
          expect(existsSync(marker)).toBe(false);
        } finally {
          agent?.close();
          human.close();
          await worker.stop();
          gate.stop();
        }
      }
      if (machineBrokers === "mixed") expect(kinds.size).toBe(2);
    },
    60000,
  );

  // Consecutive machines put one launcher on each broker in mixed runs.
  for (const partition of ["relink", "timeout"] as const) {
    const run = async () => {
      const gate = bridgeGate(target.url, token);
      const worker = new Machine(`ch${partition}`, { url: gate.url } as Target, token);
      if (worker.native) worker.env.SCP_CLI_ARGV = JSON.stringify(worker.program);
      const grace = 4000;
      if (partition === "timeout") {
        worker.env.SCP_TEST_HOOKS = "1";
        worker.env.SCP_TEST_CHAT_GRACE_MS = String(grace);
      }
      const human = await RelayClient.connect(socketPath(desk.env.SCP_DIR!));
      const pids = join(worker.root, "pids");
      const alive = (pid: number) => {
        try {
          process.kill(pid, 0);
          return true;
        } catch {
          return false;
        }
      };
      writeFileSync(
        join(worker.root, "codex"),
        `#!/bin/sh
trap 'echo late; exit' TERM
${partition === "relink" ? `sh -c 'trap "" TERM; touch "${pids}.ready"; exec sleep 120'` : "sleep 120"} &
echo "$$ $! $PPID" > "${pids}"
wait
echo late
`,
        { mode: 0o755 },
      );
      worker.env.PATH = `${worker.root}:${worker.env.PATH}`;
      let agent: RelayClient | undefined;
      let chat: string | undefined;
      try {
        await human.hello({ human: true, tty: true });
        await worker.start();
        agent = await RelayClient.connect(socketPath(worker.env.SCP_DIR!));
        await agent.hello({ claim: { handle: "worker", harness: "codex", cwd: worker.root, exact: true } });
        const path = join(worker.root, "local-session.jsonl");
        writeFileSync(path, "worker history\n");
        await agent.request("event", { kind: "tool", session_id: "local-session", transcript_path: path });
        if (gate.sources) await waitFor(() => gate.reported, "the hub to accept the source report");
        const address = `acme/${worker.name}/worker`;
        await waitFor(async () => (await desk.list()).some((e) => e.address === address), "the worker mirror");
        const space = `acme/${worker.name}`;
        await human.request("obj_space_create", { slug: worker.name, key: worker.name.toUpperCase(), org: true });
        await human.request("obj_space_member", { space, principal: address, role: "member" });
        const item = await human.request<{ id: string }>("obj_create", { space, kind: "issue", title: "work", agent: address });
        chat = (await human.request<{ id: string }>("obj_chat_start", { item: item.id, mode: "seeded" })).id;
        await waitFor(async () => {
          const { chats } = await human.request<{ chats: { id: string; state: string }[] }>("obj_chats", { item: item.id });
          return chats.some((c) => c.id === chat && c.state === "ready");
        }, "ready launcher");
        const sender = await Wire.connect(target.url, token);
        try {
          await sender.hello({ machine: "desk", human: true, tty: true });
          await sender.result("obj_chat_send", { chat, text: "long question" });
        } finally {
          await sender.close();
        }
        const [leader, descendant, launcher] = await waitFor(() => {
          if (!existsSync(pids) || (partition === "relink" && !existsSync(`${pids}.ready`))) return false;
          const values = readFileSync(pids, "utf8").trim().split(" ").map(Number);
          return values.length === 3 && values.every((p) => p > 0) && values;
        }, "long turn");
        expect(gate.syncs).toBeGreaterThan(0);
        if (partition === "relink") {
          gate.disconnect();
          await waitFor(async () => !(await status(worker)).broker.connected, "worker disconnected");
          await human.request("obj_chat_end", { chat });
          const before = gate.syncs;
          gate.offline = false;
          await worker.linked(20_000);
          expect(gate.syncs).toBeGreaterThan(before);
        } else {
          gate.hang = true;
          await waitFor(() => gate.hungStateAt && gate.lostSync, "hung state and lost sync response", 20_000);
        }
        // The last ready preceded the first lost report. Allow 10 s for launcher cleanup and 5 s for polling under load.
        const deadline = (gate.hungStateAt ? gate.hungStateAt + grace : performance.now()) + 10_000 + 5000;
        await waitFor(() => !alive(leader!) && !alive(descendant!) && !alive(launcher!), "launcher and child group exit", deadline - performance.now());
        expect(gate.replies).toBe(0);
        const said = await human.request<{ messages: { from: string }[] }>("obj_chat_messages", { chat });
        expect(said.messages.some((m) => m.from === "chat")).toBe(false);
        expect(await agent.request("whoami")).toMatchObject({ address: "local/worker" });
      } finally {
        if (chat) await human.request("obj_chat_end", { chat }).catch(() => {});
        human.close();
        agent?.close();
        await worker.stop();
        gate.stop();
      }
    };
    test(`chat_sync stops a long side turn on ${partition} without a late reply or unrelated close`, run, partition === "timeout" ? 90_000 : 180_000);
  }

  test("a forwarded objectives call keeps the hub's failing op and current version in its error", async () => {
    const m = machine("objerr");
    await m.start();
    await m.linked();
    const human = await BrokerWire.connect(socketPath(m.env.SCP_DIR!));
    await human.hello({ human: true, tty: true });
    try {
      await human.request("obj_space_create", { slug: "orgerr", key: "ORGE", org: true });
      const item = await human.request<{ id: string; version: number }>("obj_create", { space: "acme/orgerr", kind: "issue", title: "work" });
      const failure = async (p: Promise<unknown>) => {
        try {
          await p;
        } catch (error) {
          if (error instanceof WireError) return error.data;
          throw error;
        }
        throw new Error("the call succeeded");
      };
      const stale = await failure(human.request("obj_update", { item: item.id, set: { title: "a" }, if_version: item.version + 5 }));
      expect(stale).toMatchObject({ code: "conflict", version: item.version });
      const batch = await failure(
        human.request("obj_batch", {
          ops: [
            { method: "obj_update", params: { item: item.id, set: { title: "b" } } },
            { method: "obj_update", params: { item: item.id, set: { title: "c" }, if_version: item.version } },
          ],
        }),
      );
      expect(batch).toMatchObject({ code: "conflict", op: 1, version: item.version + 1 });
    } finally {
      await human.close();
    }
  }, 60000);

  test("an org item's ask through a broker waits past the bridge's reply timeout for an answer that comes late", async () => {
    const one = machine("waitone");
    const two = machine("waittwo");
    await one.start();
    await two.start();
    const dan = await two.claim("dan");
    const human = await RelayClient.connect(socketPath(one.env.SCP_DIR!));
    await human.hello({ human: true, tty: true });
    await waitFor(async () => (await desk.list()).some((e) => e.address === "acme/waittwo/dan"), "the mirror");
    await human.request("obj_space_create", { slug: "late", key: "LATE", org: true });
    await human.request("obj_space_member", { space: "acme/late", principal: "acme/waittwo/dan", role: "member" });
    const item = await human.request<{ id: string }>("obj_create", { space: "acme/late", kind: "issue", title: "decide", agent: "acme/waittwo/dan" });
    const asking = human.request<{ pending: boolean; answer: unknown }>("obj_ask", { item: item.id, text: "A or B?", wait_s: 30 });
    type Asked = { id: string; from: { address: string }; body: { text: string } };
    const asked = await waitFor(async () => {
      const got = (await dan.request<{ messages: Asked[] }>("inbox", {})).messages;
      return got.find((m) => m.body.text.includes("A or B?"));
    }, "the ask");
    await Bun.sleep(17_000);
    await dan.request("send", { to: asked.from.address, kind: "reply", reply_to: asked.id, body: "B" });
    const answered = await asking;
    expect(answered.pending).toBe(false);
    expect(answered.answer).not.toBeNull();
  }, 60000);

  test("a message from another machine runs a hibernated agent's waker and lands once it is claimed", async () => {
    const m = machine("sleeper");
    const record = join(m.root, "wake.json");
    const script = join(m.root, "wake.ts");
    writeFileSync(
      join(m.env.XDG_CONFIG_HOME!, "scp", "wakers.json"),
      JSON.stringify({ vm: { command: [process.execPath, "--no-env-file", script], timeout_s: 5 } }),
    );
    writeFileSync(
      script,
      `const input = await new Response(Bun.stdin.stream()).text();\nconst env = Object.fromEntries(Object.entries(process.env).filter(([k]) => k.startsWith("SCP_WAKE_")));\nawait Bun.write(${JSON.stringify(record)}, JSON.stringify({ input: JSON.parse(input), env }));\n`,
    );
    await m.start();
    await m.claim("ada");
    await m.json(["hibernate", "--wake", "vm", "--ref", "box-42", "--as", "ada"]);
    await waitFor(async () => (await desk.list()).some((e) => e.address === "acme/sleeper/ada" && e.presence === "hibernated"), "hibernated mirror");
    const sent = await desk.send("bob", "sleeper/ada", "PRIVATE-QUEUED-BODY");
    expect(sent.deliveries[0]).toMatchObject({ queued: true, hibernated: true });
    const woken = await waitFor(() => {
      if (!existsSync(record)) return false;
      try {
        return JSON.parse(readFileSync(record, "utf8"));
      } catch {
        return false;
      }
    }, "waker run");
    expect(woken.input).toMatchObject({ provider: "vm", ref: "box-42", endpoint: "local/ada", message: { id: sent.id } });
    expect(woken.env).toMatchObject({ SCP_WAKE_PROVIDER: "vm", SCP_WAKE_REF: "box-42", SCP_WAKE_HANDLE: "ada", SCP_WAKE_MESSAGE_ID: sent.id });
    expect(JSON.stringify(woken)).not.toContain("PRIVATE-QUEUED-BODY");
    await m.claim("ada");
    await waitFor(async () => (await desk.list()).some((e) => e.address === "acme/sleeper/ada" && e.presence === "online"), "resumed mirror");
    expect((await m.inbox("ada")).filter((e) => e.id === sent.id)).toHaveLength(1);
  }, 60000);

  test("a spawn's handback on a linked broker reaches the hub's watchers as local traffic of kind handback", async () => {
    const hub = await Wire.connect(target.url, token);
    sockets.push(hub);
    await hub.hello({ machine: "onlooker", bridge: true });
    await hub.result("watch");
    const gate = bridgeGate(target.url, token);
    const bench = new Machine("bench", { url: gate.url } as Target, token);
    const clients: RelayClient[] = [];
    try {
      writeFileSync(
        join(bench.env.XDG_CONFIG_HOME!, "scp/cloud.json"),
        JSON.stringify({ bridge: true, machine: bench.name, url: gate.url, mirror: ["harness:cli", "harness:relay"] }),
      );
      await bench.start({ cloud: false });
      await bench.linked();
      const lead = await bench.claim("lead");
      const joinWorker = async (handle: string, harness: string) => {
        const { token: grant } = await lead.grant({ name: handle, spawn: true });
        const client = await RelayClient.connect(socketPath(bench.env.SCP_DIR!));
        clients.push(client);
        await client.hello({ claim: { handle, harness, grant } });
        return grant;
      };
      const hidden = await joinWorker("hidden", "codex");
      const grant = await joinWorker("worker", "cli");
      const rows = async () => (await hub.result<{ endpoints: { address: string }[] }>("list", { all: true })).endpoints.map((e) => e.address);
      await waitFor(async () => {
        const mirrored = await rows();
        return mirrored.includes("acme/bench/lead") && mirrored.includes("acme/bench/worker");
      }, "spawner and worker mirrored");
      const exited = await lead.spawnExit({ grant, code: 0, output: "PRIVATE-HANDBACK-OUTPUT" });
      const never = await lead.grant({ name: "never", spawn: true });
      const system = await lead.spawnExit({ grant: never.token, code: 5 });
      const unmirrored = await lead.spawnExit({ grant: hidden, code: 0 });
      const { messages } = await lead.request<{ messages: { id: string; thread: string; from: { address: string } }[] }>("inbox");
      expect(messages.find((m) => m.id === system.handback)?.from.address).toBe("local/relay");
      expect(messages.find((m) => m.id === unmirrored.handback)?.from.address).toBe("local/hidden");
      const stored = messages.find((m) => m.id === exited.handback)!;
      const marker = await lead.request<{ id: string }>("send", { to: "worker", body: "PRIVATE-MARKER-BODY" });
      const hashed = (id: string) => createHash("sha256").update(id).digest("hex").slice(0, 32);
      const local = () => hub.notifications("fleet").filter((e) => e.local === true);
      await waitFor(() => local().some((e) => e.id === hashed(marker.id)), "the marker's local event");
      expect(await rows()).not.toContain("acme/bench/hidden");
      // The hub silently discards reports from unknown handles.
      expect(gate.localEvents.filter((e) => e.kind === "handback").map((e) => e.id)).toEqual([hashed(stored.id)]);
      const before = local().slice(
        0,
        local().findIndex((e) => e.id === hashed(marker.id)),
      );
      expect(before.filter((e) => e.kind === "handback")).toEqual([
        {
          type: "message",
          local: true,
          machine: "bench",
          kind: "handback",
          from: "acme/bench/worker",
          to: ["acme/bench/lead"],
          id: hashed(stored.id),
          thread: hashed(stored.thread),
          at: expect.anything(),
        },
      ]);
      expect(JSON.stringify(hub.notifications("fleet"))).not.toMatch(/PRIVATE-(HANDBACK-OUTPUT|MARKER-BODY)/);
    } finally {
      for (const client of clients) client.close();
      await bench.stop().finally(() => gate.stop());
    }
  }, 60000);
});

/** One machine's link. Drop selected responses while leaving its broker and launcher connected. */
function bridgeGate(url: string, token: string) {
  type Link = { hub: WebSocket; held: Map<number, string> };
  const links = new Set<WebSocket>();
  const gate = {
    localEvents: [] as { kind: string; id: string }[],
    syncs: 0,
    replies: 0,
    offline: false,
    hang: false,
    hungStateAt: 0,
    lostSync: false,
    sources: false,
    reported: false,
    pauseStart: false,
    resume: undefined as (() => void) | undefined,
    disconnect() {
      gate.offline = true;
      for (const link of links) link.close();
    },
    stop() {
      gate.disconnect();
      server.stop(true);
    },
  };
  const server = Bun.serve<Link>({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(req, server) {
      if (gate.offline) return new Response(null, { status: 503 });
      if (new URL(req.url).pathname !== "/v1/relay/ws") return new Response(null, { status: 404 });
      const hub = new WebSocket(`${url.replace(/^http/, "ws")}/v1/relay/ws`, { headers: { authorization: `Bearer ${token}` } });
      await new Promise<void>((resolve) => {
        hub.onopen = () => resolve();
        hub.onclose = () => resolve();
      });
      if (!gate.offline && hub.readyState === WebSocket.OPEN && server.upgrade(req, { data: { hub, held: new Map() } })) return;
      hub.close();
      return new Response(null, { status: 503 });
    },
    websocket: {
      open(socket) {
        const { hub, held } = socket.data;
        links.add(hub);
        hub.onclose = () => socket.close();
        hub.onmessage = ({ data }) => {
          const frame = JSON.parse(String(data));
          if (frame.result?.chat_sources) gate.sources = true;
          if (held.get(frame.id) === "mirror" && frame.result) gate.reported = true;
          if (gate.pauseStart && frame.method === "obj_chat") {
            gate.resume = () => socket.send(String(data));
            return;
          }
          const method = held.get(frame.id);
          if (method === "obj_chat_sync") gate.lostSync = true;
          else if (method === "obj_chat_state") gate.hungStateAt ||= performance.now();
          else socket.send(String(data));
        };
      },
      message(socket, data) {
        const { id, method, params } = JSON.parse(String(data));
        if (method === "local_events") gate.localEvents.push(...params.events);
        const op = method === "obj_forward" ? params.method : method;
        if (method === "mirror" && params.endpoints.some((v: { chat_source?: unknown }) => v.chat_source)) socket.data.held.set(id, "mirror");
        if (op === "obj_chat_sync") gate.syncs++;
        if (op === "obj_chat_reply") gate.replies++;
        if (gate.hang && (op === "obj_chat_state" || (op === "obj_chat_sync" && gate.hungStateAt))) socket.data.held.set(id, op);
        if (socket.data.hub.readyState === WebSocket.OPEN) socket.data.hub.send(String(data));
      },
      close(socket) {
        links.delete(socket.data.hub);
        socket.data.hub.close();
      },
    },
  });
  return Object.assign(gate, { url: `http://127.0.0.1:${server.port}` });
}
