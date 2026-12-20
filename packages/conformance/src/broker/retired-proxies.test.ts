import { Database } from "bun:sqlite";
import { expect } from "bun:test";
import { join } from "node:path";
import { startFakeHubServer } from "@scp-dev/broker/testing";
import type { Envelope } from "@scp-dev/core";
import { waitFor } from "../targets";
import { Wire } from "../wire";
import { type BrokerFixture, brokerSuite, test } from "./suite";
import { refusal, type View } from "./wire";

async function stopped<T>(broker: BrokerFixture, check: (db: Database) => T) {
  await broker.closeWires();
  await broker.target.stop();
  const db = new Database(join(broker.target.dir, "relay.db"), { readwrite: true });
  try {
    return check(db);
  } finally {
    db.close();
  }
}

brokerSuite("broker retired proxies", (start) => {
  test("a relink preserves contact senders and their original deliveries", async () => {
    const hub = startFakeHubServer({
      tokens: { t: { tokenId: "team", user: "team" }, a: { tokenId: "alice", user: "alice" } },
      contacts: [["team", "alice"]],
    });
    try {
      const desk = await start({
        env: { SCP_TOKEN: "t", SCP_RELAY: hub.url, SCP_MACHINE: "desk" },
        files: { "config/scp/cloud.json": JSON.stringify({ bridge: true, machine: "desk", private_ok: true }) },
      });
      const viewer = await desk.human();
      const receiver = await desk.agent("receiver", "test");
      const state = (wanted: string) => waitFor(async () => (await viewer.request("cloud_status")).state === wanted, wanted);
      await state("linked");
      const lab = await Wire.connect(hub.url, "t");
      const alice = await Wire.connect(hub.url, "a");
      const human = { address: "local/", kind: "human", harness: "human", presence: "online" };
      await lab.hello({ machine: "lab", bridge: true });
      await lab.result("mirror", { full: true, endpoints: [human] });
      await alice.hello({ machine: "home", bridge: true });
      await alice.result("mirror", {
        full: true,
        endpoints: [human, { address: "local/worker", kind: "agent", harness: "test", presence: "online", parent_ep: null, depth: 0 }],
      });
      const listed = async () => (await viewer.request<{ endpoints: View[] }>("list", { all: true })).endpoints.find((e) => e.address === "team/lab/")?.id;
      const mirror = await waitFor(listed, "lab human");
      const to = "team/desk/receiver";
      await waitFor(async () => (await hub.hub("team").xlist("usr_alice")).some((e) => e.address === to), "receiver on the hub");

      const inbox = (after = 0) => receiver.request<{ messages: Envelope[]; next: number }>("inbox", { after, wait_s: 5 });
      let cursor = 0;
      const send = async (when: string) => {
        const messages: Envelope[] = [];
        for (const [from, address] of [
          ["", "alice/me"],
          ["worker", "alice/home/worker"],
        ] as const) {
          const body = `${address} ${when}`;
          await alice.result("forward", { from, tty: !from, params: { to, body } });
          const page = await inbox(cursor);
          expect(page.messages).toMatchObject([{ body: { text: body }, from: { address } }]);
          cursor = page.next;
          messages.push(page.messages[0]!);
        }
        return messages;
      };
      const first = await send("before");
      const socket = hub.sockets("team").find((s) => s.conn.machine === "desk")!;
      socket.close(4000, "replaced");
      await state("parked");
      await waitFor(() => !hub.sockets("team").includes(socket), "desk socket to close");
      await viewer.request("bridge_relink");
      await state("linked");
      expect(await listed()).toBe(mirror);
      expect((await inbox()).messages).toEqual(first);
      expect(await refusal(receiver.request("send", { to: "alice/me", body: "reply" }))).toBe("invalid_params");
      const second = await send("after");
      expect(second.map((m) => m.from.endpoint)).toEqual(first.map((m) => m.from.endpoint));
      expect((await inbox()).messages).toEqual([...first, ...second]);
      await stopped(desk, (db) => {
        expect(db.query("SELECT id, remote FROM endpoints WHERE auth = 'contact' OR substr(handle, 1, 6) = '_gone_' ORDER BY remote").all()).toEqual([
          { id: first[1]!.from.endpoint, remote: "@alice/home/worker" },
          { id: first[0]!.from.endpoint, remote: "@alice/me" },
        ]);
        for (const { id, seq } of first) {
          expect(db.query("SELECT endpoint, seq FROM deliveries WHERE message_id = ?").all(id)).toEqual([{ endpoint: receiver.id, seq }]);
        }
      });
      await alice.close();
      await lab.close();
    } finally {
      await hub.stop();
    }
  });

  for (const path of ["early retention", "handle bound"]) {
    test(`${path} collects only old retired proxies without mail`, async () => {
      const broker = await start();
      const human = await broker.human();
      const receiver = await broker.agent("receiver", "test");
      const send = (body: string) => human.request<{ id: string; deliveries: { seq: number }[] }>("send", { to: receiver.address, body });
      const pending = await send("pending");
      const sent = await send("sent");
      const day = 86_400_000;
      const now = Date.now();
      const bound = path === "handle bound";
      const old = now - (bound ? 31 : 2) * day;
      const locals = (db: Database) => db.query("SELECT id, handle FROM endpoints WHERE handle IN ('_human', '_relay') ORDER BY handle").all();
      const original = await stopped(broker, (db) => {
        db.query("UPDATE endpoints SET created_at = ?, last_seen = ? WHERE handle IN ('_human', '_relay')").run(old, old);
        const insert = db.query("INSERT INTO endpoints (id, kind, handle, remote, created_at, last_seen, hook_ended) VALUES (?, ?, ?, ?, ?, ?, ?)");
        for (const kind of ["human", "system"]) {
          insert.run(kind, kind, `_gone_${kind}`, null, old, old, bound ? now : null);
          if (bound) insert.run(`idle_${kind}`, kind, `_gone_idle_${kind}`, null, old, old, null);
          insert.run(`recent_${kind}`, kind, `_gone_recent_${kind}`, null, now, now, null);
          insert.run(`live_${kind}`, kind, `_r_live_${kind}`, kind === "human" ? "lab/" : "team/relay", old, old, null);
        }
        insert.run("pending", "human", "_gone_pending", null, old, old, bound ? now : null);
        insert.run("sent", "system", "_gone_sent", null, old, old, bound ? now : null);
        db.query("UPDATE deliveries SET endpoint = 'pending' WHERE message_id = ?").run(pending.id);
        db.query("UPDATE messages SET from_ep = 'sent' WHERE id = ?").run(sent.id);
        return locals(db);
      });
      expect(original).toHaveLength(2);
      const sweep = async () => {
        await broker.target.start();
        await broker.human();
      };
      const checkRows = async (expected: string[], check?: (db: Database) => void) => {
        await stopped(broker, (db) => {
          expect(locals(db)).toEqual(original);
          const ids = db.query<{ id: string }, []>(
            "SELECT id FROM endpoints WHERE kind IN ('human', 'system') AND handle NOT IN ('_human', '_relay') ORDER BY id",
          );
          expect(ids.all().map((r) => r.id)).toEqual(["live_human", "live_system", "recent_human", "recent_system", ...expected].sort());
          check?.(db);
        });
      };
      await sweep();
      const recipient = await broker.agent("receiver", "test");
      expect(await recipient.request("inbox", { after: 0 })).toMatchObject({
        messages: [{ id: sent.id, from: { endpoint: "sent", address: "local/_gone_sent" } }],
      });
      await checkRows(["pending", "sent"], (db) => {
        expect(db.query("SELECT endpoint, seq, acked_at FROM deliveries WHERE message_id = ?").all(pending.id)).toEqual([
          { endpoint: "pending", seq: pending.deliveries[0]!.seq, acked_at: null },
        ]);
        expect(db.query("SELECT from_ep FROM messages WHERE id = ?").get(sent.id)).toEqual({ from_ep: "sent" });
        db.query("UPDATE deliveries SET expires_at = ? WHERE message_id IN (?, ?)").run(now, pending.id, sent.id);
        db.query("UPDATE messages SET expires_at = ? WHERE id = ?").run(now, sent.id);
      });
      await sweep();
      await checkRows(bound ? ["sent"] : [], (db) => {
        expect(db.query("SELECT from_ep FROM messages WHERE id = ?").get(sent.id)).toEqual({ from_ep: "sent" });
        db.query("UPDATE messages SET expires_at = 1 WHERE id = ?").run(sent.id);
      });
      if (bound) {
        await sweep();
        await checkRows([]);
      }
    });
  }
});
