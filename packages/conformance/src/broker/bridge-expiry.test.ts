import { expect, spyOn } from "bun:test";
import type { BridgeStatus } from "@scp-dev/broker";
import { startFakeHubServer } from "@scp-dev/broker/testing";
import { waitFor } from "../targets";
import { brokerSuite, test } from "./suite";
import type { BrokerFrame } from "./wire";

brokerSuite("broker bridge", (start) => {
  test("a mirror at grant expiry before the alarm reconnects without a refusal and restores delivery", async () => {
    let now = Date.now();
    const hub = startFakeHubServer({ tokens: { t: { tokenId: "tok", user: "team" } }, now: () => now, grantLifetimeMs: 1000 });
    const machine = (name: string) =>
      start({
        env: { SCP_TOKEN: "t", SCP_RELAY: hub.url, SCP_MACHINE: name },
        files: { "config/scp/cloud.json": JSON.stringify({ bridge: true, machine: name, private_ok: true }) },
      });
    try {
      const desk = await machine("desk");
      const observer = await desk.observer();
      const linked = async () => {
        const status = await observer.request<BridgeStatus>("cloud_status");
        expect(status.state).not.toBe("parked");
        return status.connected && status.state === "linked";
      };
      await waitFor(linked, "desk to link");
      const socket = hub.sockets("team")[0]!;
      expect(socket.conn.grantBinding).toBeDefined();
      const requests = spyOn(hub.hub("team"), "message");
      const frames = spyOn(socket, "send");
      const closes = spyOn(socket, "close");
      now = socket.conn.grant.expiresAt;
      const sender = await desk.agent("sender");
      await waitFor(() => closes.mock.calls.length || frames.mock.calls.some(([text]) => JSON.parse(text).error), "the expiry response or close");
      expect(requests.mock.calls.some(([s, text]) => s === socket && JSON.parse(String(text)).method === "mirror")).toBe(true);
      const replies = frames.mock.calls.map(([text]) => JSON.parse(text) as BrokerFrame);
      expect(replies.map((frame) => frame.error?.data?.code)).not.toContain("unauthorized");
      expect(closes.mock.calls[0]?.[0]).toBe(4001);
      await waitFor(async () => {
        const fresh = hub.sockets("team").some((s) => s.conn.machine === "desk" && s.conn.id !== socket.conn.id && s.conn.grant.expiresAt > now);
        return (await linked()) && fresh;
      }, "desk to reconnect with a fresh grant");

      const receiver = await (await machine("lab")).agent("receiver");
      await waitFor(async () => {
        const { endpoints } = await sender.request<{ endpoints: { address: string }[] }>("list");
        return endpoints.some((e) => e.address === "team/lab/receiver");
      }, "lab's receiver on desk");
      const sent = await sender.request<{ id: string }>("send", { to: "lab/receiver", body: "after expiry" });
      expect(await receiver.request("inbox", { wait_s: 5 })).toMatchObject({
        messages: [{ id: sent.id, body: { text: "after expiry" }, from: { address: "team/desk/sender" } }],
      });
    } finally {
      await hub.stop();
    }
  });
});
