import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import type { SendResult } from "@scp-dev/core";
import { COMPAT_FIXTURE, compatProgram, COMPAT_VERSION, PARTS_COMPAT_FIXTURE, PARTS_COMPAT_VERSION } from "./compat";
import { compatConformance } from "./environment";
import { currentProgram, ensureBuilt, Machine } from "./machines";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

/**
 * each pinned release against this one. The release before local/ addresses also runs as the desk a runner starts a worker on, since a
 * runner's request keeps `parent` as `me/<machine>/<handle>` for it, and as both CLIs on this release's brokers, as the hooks and MCP
 * servers of sessions opened before an upgrade go on running
 */
const PINS = [
  { fixture: COMPAT_FIXTURE, version: COMPAT_VERSION, variants: ["old pair", "old laptop", "old desk"] as const },
  { fixture: PARTS_COMPAT_FIXTURE, version: PARTS_COMPAT_VERSION, variants: ["old desk", "old CLIs on new brokers"] as const },
];

for (const name of targetNames) {
  for (const { fixture, version, variant } of PINS.flatMap((pin) => pin.variants.map((variant) => ({ ...pin, variant })))) {
    describe(`${name} CLI ${version} ${variant} compatibility`, () => {
      if (name === "docker") {
        test.skip("pinned broker compatibility does not support docker");
        return;
      }
      if (!compatConformance || !enabled(name)) {
        test.skip(!compatConformance ? "requires SCP_CONFORMANCE_COMPAT=1" : "requires SCP_RELAY_BIN");
        return;
      }
      const target = new ProcessTarget(name);
      const machines: Machine[] = [];
      const sockets: Wire[] = [];
      let laptop: Machine;
      let desk: Machine;
      let observer: Wire;
      let hello: Record<string, unknown>;
      let cleanupInstall: (() => void) | undefined;
      beforeAll(async () => {
        const install = await compatProgram(fixture, version);
        cleanupInstall = install.cleanup;
        const program = install.program;
        ensureBuilt();
        await target.start();
        const { token } = await target.mint("acme", "ada", { device: true });
        const upgraded = variant === "old CLIs on new brokers" ? currentProgram : undefined;
        laptop = new Machine("laptop", target, token, variant === "old desk" ? undefined : program, upgraded);
        desk = new Machine("desk", target, token, variant === "old laptop" ? undefined : program, upgraded);
        machines.push(laptop, desk);
        const config = join(laptop.env.XDG_CONFIG_HOME!, "scp");
        mkdirSync(config, { recursive: true });
        writeFileSync(join(config, "wakers.json"), JSON.stringify({ vm: { command: ["node", join(laptop.root, "wake.cjs")], timeout_s: 2 } }));
        writeFileSync(
          join(laptop.root, "wake.cjs"),
          `let input = ""; process.stdin.on("data", c => input += c); process.stdin.on("end", () => require("node:fs").writeFileSync(process.env.HOME + "/wake.json", JSON.stringify({input: JSON.parse(input), env: Object.fromEntries(Object.entries(process.env).filter(([k]) => k.startsWith("SCP_WAKE_")))})));`,
        );
        await Promise.all(machines.map((m) => m.start()));
        await Promise.all([laptop.claim("ada"), desk.claim("bob")]);
        observer = await Wire.connect(target.url, token);
        sockets.push(observer);
        hello = await observer.hello({ machine: "observer", bridge: true });
      }, 180000);
      afterAll(async () => {
        const results = await Promise.allSettled([...sockets.map((s) => s.close()), ...machines.map((m) => m.stop())]);
        try {
          await target.stop();
        } finally {
          cleanupInstall?.();
        }
        const errors = results.filter((r) => r.status === "rejected").map((r) => r.reason);
        if (errors.length) throw new AggregateError(errors, "fixture cleanup failed");
      });
      /** whether `m` runs the pinned CLI */
      const old = (m: Machine) => (m === laptop ? variant !== "old desk" : variant !== "old laptop");
      /** whether `m`'s broker is the pinned release's: a pinned CLI may run this release's broker, or its native one (SCP_MACHINE_BROKERS) */
      const oldBroker = (m: Machine) => old(m) && !m.native && variant !== "old CLIs on new brokers";
      /** how `m`'s broker renders an endpoint of this account's other machine `key`: a pinned one under `me/`, this one under the account */
      const remoteOn = (m: Machine, key: string) => `${oldBroker(m) ? "me" : "acme"}/${key}`;
      /** how `m`'s CLI reads its own endpoint `handle`: a pinned one as `me/`, from any broker */
      const localOn = (m: Machine, handle: string) => `${old(m) ? "me" : "local"}/${handle}`;
      /** how `m`'s broker writes its own endpoint `handle` where no client reads it, as a waker's input */
      const brokerLocal = (m: Machine, handle: string) => `${oldBroker(m) ? "me" : "local"}/${handle}`;
      const hubList = async () =>
        (await observer.result<{ endpoints: { address: string; presence: string; wake?: string | null }[] }>("list", { all: true })).endpoints;
      test("version pin matches the fixture manifest", () => {
        const manifest = JSON.parse(readFileSync(join(fixture, "package.json"), "utf8"));
        expect(manifest.dependencies["@scp-dev/cli"]).toBe(version);
      });
      test("hello metadata and bridge link", async () => {
        await Promise.all(machines.map((m) => m.linked()));
        for (const m of machines) m.assertIsolated();
        expect(hello.endpoints).toEqual(
          expect.arrayContaining([
            expect.objectContaining({ address: "acme/laptop/ada", machine: "laptop" }),
            expect.objectContaining({ address: "acme/desk/bob", machine: "desk" }),
          ]),
        );
        await waitFor(async () => {
          const endpoints = await hubList();
          return ["acme/laptop/ada", "acme/desk/bob"].every((address) => endpoints.some((e) => e.address === address && e.presence === "online"));
        }, "both agents online on the hub");
      });
      test("mirror reaches the peer and hub", async () => {
        await waitFor(async () => (await desk.list()).some((e) => e.address === remoteOn(desk, "laptop/ada")), "old mirror on peer");
        await waitFor(async () => (await laptop.list()).some((e) => e.address === remoteOn(laptop, "desk/bob")), "peer mirror on old");
        expect(await hubList()).toContainEqual(expect.objectContaining({ address: "acme/laptop/ada", presence: "online" }));
      });
      test("two bridged machines exchange a message and reply on the same thread", async () => {
        const sent = await laptop.send("ada", "desk/bob", "hello desk");
        expect(sent.deliveries).toHaveLength(1);
        const incoming = await waitFor(async () => (await desk.inbox("bob", true)).find((m) => m.id === sent.id), "desk inbox");
        expect(incoming.from.address).toBe(remoteOn(desk, "laptop/ada"));
        expect(incoming.body.text).toBe("hello desk");
        const reply = await desk.json<SendResult>(["reply", sent.id, "hello laptop", "--as", "bob"]);
        expect(reply.thread).toBe(sent.thread);
        const received = await waitFor(async () => (await laptop.inbox("ada", true)).find((m) => m.id === reply.id), "laptop reply");
        expect(received.thread).toBe(sent.thread);
        expect(received.from.address).toBe(remoteOn(laptop, "desk/bob"));
        expect(received.body.text).toBe("hello laptop");
        expect(received.reply_to).toBe(sent.id);
        for (const to of [received.from.address, "me/desk/bob", "acme/desk/bob"]) {
          const again = await laptop.send("ada", to, `to ${to}`);
          await waitFor(async () => (await desk.inbox("bob", true)).some((m) => m.id === again.id), `desk inbox by ${to}`);
        }
        await Promise.all([laptop.inbox("ada"), desk.inbox("bob")]);
      }, 60000);
      const mixed = variant === "old laptop" || variant === "old desk";
      if (mixed)
        test("an old broker's agents are never admitted to a topic and get no topic message", async () => {
          const [fresh, old, sender, oldName] = variant === "old laptop" ? [desk, laptop, "bob", "laptop/ada"] : [laptop, desk, "ada", "desk/bob"];
          const client = await fresh.claim(sender);
          const code = (call: Promise<unknown>) =>
            call.then(
              () => "ok",
              (error: { code?: string }) => error.code ?? "error",
            );
          await waitFor(async () => (await code(client.request("topic_create", { topic: "acme/#compat", open: "org" }))) === "ok", "topic created");
          // a fixture on the native broker runs the current one under the pinned CLI, so the hub knows its agents and refuses for want of authority
          expect(await code(client.request("topic_add", { topic: "acme/#compat", endpoint: oldName }))).toBe(old.native ? "scope_refused" : "not_found");
          const sent = await client.request<{ id: string; reached: number; refused: number }>("publish", { topic: "acme/#compat", body: "new only" });
          expect(sent).toMatchObject({ reached: 0, refused: 0 });
          await Bun.sleep(1000);
          expect((await old.inbox(oldName.split("/")[1]!, true)).some((m) => m.body.text === "new only")).toBe(false);
        }, 60000);
      test("hibernate mirrors, queues, invokes the waker and clears on claim", async () => {
        await laptop.json(["hibernate", "--wake", "vm", "--ref", "box-42", "--as", "ada"]);
        await waitFor(
          async () => (await desk.list()).some((e) => e.address === remoteOn(desk, "laptop/ada") && e.presence === "hibernated"),
          "hibernated peer mirror",
        );
        await waitFor(async () => (await hubList()).some((e) => e.address === "acme/laptop/ada" && e.presence === "hibernated"), "hibernated hub mirror");
        const sent = await desk.send("bob", "laptop/ada", "PRIVATE-QUEUED-BODY");
        expect(sent.deliveries[0]).toMatchObject({ queued: true, hibernated: true });
        const path = join(laptop.root, "wake.json");
        const record = await waitFor(() => {
          if (!existsSync(path)) return false;
          try {
            return JSON.parse(readFileSync(path, "utf8"));
          } catch {
            return false;
          }
        }, "fake waker");
        expect(record.input).toMatchObject({ provider: "vm", ref: "box-42", endpoint: brokerLocal(laptop, "ada"), message: { id: sent.id } });
        expect(record.env).toMatchObject({ SCP_WAKE_PROVIDER: "vm", SCP_WAKE_REF: "box-42", SCP_WAKE_HANDLE: "ada", SCP_WAKE_MESSAGE_ID: sent.id });
        expect(JSON.stringify(record)).not.toContain("PRIVATE-QUEUED-BODY");
        await laptop.claim("ada");
        await waitFor(
          async () => (await desk.list()).some((e) => e.address === remoteOn(desk, "laptop/ada") && e.presence === "online"),
          "resumed peer mirror",
        );
        await waitFor(async () => (await hubList()).some((e) => e.address === "acme/laptop/ada" && e.presence === "online" && !e.wake), "resumed hub mirror");
        expect((await laptop.inbox("ada")).filter((m) => m.id === sent.id)).toHaveLength(1);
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
            desk: { command: [process.execPath, "--no-env-file", join(import.meta.dir, "runner.ts"), runnerEnv, JSON.stringify(desk.program)], timeout_s: 10 },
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
            async () => (await laptop.list()).find((e) => e.address === remoteOn(laptop, "desk/worker") && e.parent === localOn(laptop, "ada")),
            "parent on laptop",
          );
          expect(remote.parent).toBe(localOn(laptop, "ada"));
          const local = (await desk.list()).find((e) => e.address === localOn(desk, "worker"));
          expect(local?.parent).toBe(remoteOn(desk, "laptop/ada"));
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
        const shownBy = old(laptop) ? "me" : "acme";
        expect(result.value).toMatchObject({ machine: "desk", address: `${shownBy}/desk/worker`, parent: `${shownBy}/laptop/ada` });
        const handback = await waitFor(
          async () => (await laptop.inbox("ada", true)).find((m) => m.from.address === remoteOn(laptop, "desk/worker")),
          "handback",
        );
        expect(handback.kind).toBe("message");
        expect(handback.body.text).toMatch(/^worker (me|acme)\/desk\/worker finished \(exit 0\)\n\nworker done/);
        await laptop.inbox("ada");
      }, 60000);
      test("after a graceful hub restart both brokers link again on their own and messages flow", async () => {
        await Promise.all(machines.map((m) => m.linked()));
        await target.restart();
        await waitFor(
          async () => {
            const status = await Promise.all(machines.map((m) => m.json<{ broker: { connected: boolean } }>(["cloud", "status"])));
            return status.every((s) => s.broker.connected);
          },
          "both bridges linked again",
          90000,
        );
        const sent = await laptop.send("ada", "desk/bob", "after the restart");
        expect(sent.queued).toBeUndefined();
        await waitFor(async () => (await desk.inbox("bob", true)).find((m) => m.id === sent.id), "the message after the restart");
        await desk.inbox("bob");
      }, 120000);
      // Last in the suite: the MCP server's claim binds this test process, so a later --as of another agent would be refused.
      test("an MCP server of the machine's CLI knows its own address and sends from it", async () => {
        const mcp = Bun.spawn([...laptop.program, "mcp", "--as", "pen"], { env: laptop.env, stdin: "pipe", stdout: "pipe", stderr: "pipe" });
        const reader = (async function* () {
          let buffered = "";
          for await (const chunk of mcp.stdout as unknown as AsyncIterable<Uint8Array>) {
            buffered += new TextDecoder().decode(chunk);
            for (let at = buffered.indexOf("\n"); at !== -1; at = buffered.indexOf("\n")) {
              yield buffered.slice(0, at);
              buffered = buffered.slice(at + 1);
            }
          }
        })();
        const lines = { [Symbol.asyncIterator]: () => ({ next: () => reader.next() }) };
        const call = async (id: number, method: string, params: object) => {
          mcp.stdin.write(`${JSON.stringify({ jsonrpc: "2.0", id, method, params })}\n`);
          for await (const line of lines) {
            const frame = JSON.parse(line) as { id?: number; result?: { content?: { text: string }[] } };
            if (frame.id === id) return frame.result;
          }
          throw new Error(`the MCP server closed: ${await new Response(mcp.stderr).text()}`);
        };
        try {
          await call(1, "initialize", { protocolVersion: "2025-06-18", capabilities: {}, clientInfo: { name: "compat", version: "0" } });
          const whoami = await call(2, "tools/call", { name: "relay_whoami", arguments: {} });
          expect(whoami?.content?.[0]?.text).toContain(localOn(laptop, "pen"));
          await call(3, "tools/call", { name: "relay_send", arguments: { to: "desk/bob", body: "from the MCP server" } });
          const got = await waitFor(async () => (await desk.inbox("bob", true)).find((m) => m.body.text === "from the MCP server"), "desk inbox");
          expect(got.from.address).toBe(remoteOn(desk, "laptop/pen"));
          await desk.inbox("bob");
        } finally {
          mcp.kill();
        }
      }, 60000);
    });
  }
}
