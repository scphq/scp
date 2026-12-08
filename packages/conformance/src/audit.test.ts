import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";
import { rpc, Wire } from "./wire";

type Audit = { id: number; event: string; endpoint: string | null; ref: string | null; detail: Record<string, unknown> };
const view = (handle: string) => ({ address: `local/${handle}`, kind: "agent", harness: "cli", presence: "online", tree: handle, parent_ep: null, depth: 0 });

describe.each(targetNames)("%s hub audit log", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), 20000);
  afterAll(() => target.stop());

  test("binding, bridging, claims, resumes, acks, rejects, releases and revocations are audited as on every hub", async () => {
    const account = `audit-${crypto.randomUUID().slice(0, 8)}`;
    const { token } = await target.mint(account, "member-a", { device: true });
    const spare = await target.mint(account, "member-a", { device: true, name: "spare" });
    const sockets: Wire[] = [];
    const connect = async (credential = token) => {
      const wire = await Wire.connect(target.url, credential);
      sockets.push(wire);
      return wire;
    };
    try {
      const reader = await connect();
      await reader.hello({ observe: true });
      const log = async () => (await reader.result<{ rows: Audit[] }>("log", { limit: 1000 })).rows;
      const find = (rows: Audit[], event: string, detail: object) =>
        rows.find((row) => row.event === event && Object.entries(detail).every(([key, value]) => Bun.deepEquals(row.detail[key], value)));

      const revoked = await connect(spare.token);
      await revoked.hello({ machine: "spare", bridge: true });
      await target.revoke(spare.credentialId);
      const unbound = await waitFor(async () => find(await log(), "machine_unbind", { machine: "spare" }), "machine_unbind row", 15000);
      expect(unbound).toMatchObject({ endpoint: null, ref: "spare", detail: { machine: "spare" } });
      expect(find(await log(), "revoke", {})).toMatchObject({ endpoint: null, ref: null, detail: { sockets: 1 } });

      const alpha = await connect();
      await alpha.hello({ machine: "alpha", bridge: true });
      await alpha.result("mirror", { endpoints: [view("x")], full: true });
      await alpha.result("subscribe", { after: 0 });
      const client = await connect();
      const claimed = await client.hello({ machine: "desk", claim: { handle: "agent" } });
      const read = await client.result<{ id: string }>("send", { to: "alpha/x", body: "read" });
      const refused = await client.result<{ id: string }>("send", { to: "alpha/x", body: "refused" });
      const pushed = (id: string) => waitFor(() => alpha.notifications("deliver").find((d) => (d.message as { id: string }).id === id), "delivery");
      expect(await alpha.result("ack", { seqs: [(await pushed(read.id)).seq] })).toEqual({ acked: 1 });
      expect(await alpha.result("reject", { seq: (await pushed(refused.id)).seq, code: "policy" })).toEqual({ rejected: true });
      await alpha.result("forward", { from: "x", params: { to: "desk/agent", body: "back" } });
      const { messages } = await client.result<{ messages: { seq: number }[] }>("inbox", {});
      expect(messages.length).toBeGreaterThan(0);
      expect(await client.result("ack", { seqs: messages.map((m) => m.seq) })).toEqual({ acked: messages.length });
      expect(
        await rpc(target.url, token, { jsonrpc: "2.0", id: 1, method: "hello", params: { protocol: "scp/1", machine: "desk", resume: claimed.token } }),
      ).toMatchObject({
        result: { endpoint: { address: `${account}/desk/agent` } },
      });
      const human = await connect();
      await human.hello({ machine: "desk", human: true, tty: false });

      const rows = await log();
      const agent = `${account}/desk/agent`;
      const expected: [string, object, object][] = [
        ["machine_bind", { machine: "alpha" }, { endpoint: null, ref: "alpha", detail: { machine: "alpha", kind: "bridge" } }],
        ["bridge", { machine: "alpha" }, { endpoint: null, ref: "alpha", detail: { machine: "alpha" } }],
        ["claim", { handle: "desk/agent" }, { endpoint: agent, ref: null, detail: { handle: "desk/agent", harness: "cli" } }],
        ["machine_bind", { machine: "desk" }, { endpoint: null, ref: "desk", detail: { machine: "desk", kind: "client" } }],
        ["ack", { machine: "alpha" }, { endpoint: null, ref: null, detail: { machine: "alpha", count: 1 } }],
        ["reject", { code: "policy" }, { endpoint: `${account}/alpha/x`, ref: refused.id, detail: { code: "policy", machine: "alpha" } }],
        ["ack", { machine: undefined }, { endpoint: agent, ref: null, detail: { count: messages.length } }],
        ["resume", {}, { endpoint: agent, ref: null, detail: {} }],
        ["claim", { handle: "" }, { endpoint: `${account}/`, ref: null, detail: { handle: "", harness: "human", tty: false } }],
      ];
      const ids = expected.map(([event, key, shape]) => {
        const row = find(rows, event, key);
        expect([event, row]).toEqual([event, expect.objectContaining(shape)]);
        return row!.id;
      });
      expect(ids[1]).toBeGreaterThan(ids[0]!);
      expect(ids[3]).toBeGreaterThan(ids[2]!);

      expect(await reader.result("machines_rm", { name: "alpha" })).toEqual({ removed: "alpha", endpoints: 1 });
      expect(find(await log(), "machine_release", { machine: "alpha" })).toMatchObject({
        endpoint: null,
        ref: "alpha",
        detail: { machine: "alpha", endpoints: 1 },
      });
    } finally {
      await Promise.allSettled(sockets.map((socket) => socket.close()));
    }
  }, 30000);
});
