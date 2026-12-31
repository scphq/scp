import { test as bunTest, expect } from "bun:test";
import { startFakeHubServer } from "@scp-dev/broker/testing";
import { waitFor } from "../targets";
import { Wire } from "../wire";
import { brokerSuite, test } from "./suite";
import type { BrokerWire, View } from "./wire";

async function listed(wire: BrokerWire) {
  const { endpoints } = await wire.request<{ endpoints: View[] }>("list", { all: true });
  return endpoints.map(({ id, address, kind }) => ({ id, address, kind }));
}

brokerSuite("broker human address", (start) => {
  test("local/ lists the human and delivers mail to its inbox", async () => {
    const broker = await start();
    const human = await broker.human(false);
    const sender = await broker.agent("sender");
    const id = human.hello.endpoint!.id;
    expect((await listed(sender)).filter((row) => row.kind === "human")).toEqual([{ id, address: "local/", kind: "human" }]);
    const sent = await sender.request<{ id: string }>("send", { to: "local/", body: "human mail" });
    expect(await human.request("inbox")).toMatchObject({ messages: [{ id: sent.id, to: "local/", body: { text: "human mail" } }] });
  });

  // Both brokers copy the address as the sender wrote it into the envelope's to (SPEC 6.3 and 7.2).
  bunTest.todo("an envelope's to is the recipient's rendered address, not the me/ or bare form the sender wrote", async () => {
    const broker = await start();
    const human = await broker.human();
    const sender = await broker.agent("sender");
    const sent = await sender.request<{ id: string }>("send", { to: "me/", body: "alias mail" });
    expect(await human.request("inbox")).toMatchObject({ messages: [{ id: sent.id, to: "local/" }] });
    const back = await human.request<{ id: string }>("send", { to: "sender", body: "bare handle" });
    expect(await sender.request("inbox")).toMatchObject({ messages: [{ id: back.id, to: "local/sender" }] });
  });

  test("humans without a terminal and observers keep the local human's view after machines are released", async () => {
    const hub = startFakeHubServer({ tokens: { t: { tokenId: "tok", user: "team" } } });
    try {
      const broker = await start({
        env: { SCP_TOKEN: "t", SCP_RELAY: hub.url, SCP_MACHINE: "desk" },
        files: { "config/scp/cloud.json": JSON.stringify({ bridge: true, machine: "desk", private_ok: true }) },
        // Only the viewer's own row bypasses the send policy.
        policy: { rules: [{ match: "kind:human", send_to: [] }] },
      });
      const terminal = await broker.human();
      const local = { id: terminal.hello.endpoint!.id, address: "local/", kind: "human" };
      const machines = Array.from({ length: 8 }, (_, i) => `old${i}`);
      for (const machine of machines) {
        const peer = await Wire.connect(hub.url, "t");
        await peer.hello({ machine, bridge: true });
        await peer.result("mirror", { endpoints: [{ address: "local/", kind: "human", presence: "online" }], full: true });
      }
      await waitFor(async () => {
        const rows = await listed(terminal);
        return machines.every((name) => rows.some((row) => row.kind === "human" && row.address === `team/${name}/`));
      }, "all eight mirrored humans");
      const admin = await Wire.connect(hub.url, "t");
      await admin.hello({ observe: true });
      for (const name of machines) expect(await admin.result("machines_rm", { name })).toEqual({ removed: name, endpoints: 1 });
      await admin.close();
      await waitFor(async () => (await listed(terminal)).length === 1, "the broker to retire the mirrors");
      expect(await listed(terminal)).toEqual([local]);
      const sender = await broker.agent("sender");
      const sent = await sender.request<{ id: string }>("send", { to: "local/", body: "after release" });

      for (let i = 0; i < 3; i++) {
        await broker.restart();
        const human = await broker.human(false);
        const observer = await broker.observer();
        expect(await human.request("whoami")).toMatchObject(local);
        expect(await listed(human)).toEqual([local]);
        expect(await listed(observer)).toEqual([local]);
        expect(await human.request("inbox")).toMatchObject({ messages: [{ id: sent.id, to: "local/", body: { text: "after release" } }] });
      }
    } finally {
      await hub.stop();
    }
  });
});
