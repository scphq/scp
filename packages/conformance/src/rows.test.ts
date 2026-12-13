import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { wholeSecondBefore } from "./clock";
import { enabled, ProcessTarget, type Target, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

type Row = { id: string; address: string; kind: string; harness: string | null; presence: string; last_seen: string | null; [key: string]: unknown };
type Announcement = { machine: string; endpoints: Row[]; full: boolean };
const HOUR = 3_600_000;
const view = (handle: string, extra: object = {}) => ({
  address: `local/${handle}`,
  kind: "agent",
  harness: "cli",
  presence: "online",
  tree: handle,
  parent_ep: null,
  depth: 0,
  ...extra,
});
const rows = async (wire: Wire, params: object = { all: true }) => (await wire.result<{ endpoints: Row[] }>("list", params)).endpoints;
const failure = async (wire: Wire, method: string, params: object) => (await wire.call(method, params)).error?.data?.code;
const secret = `ghp_${"a1".repeat(18)}`;

async function fixture(
  target: Target,
  run: (f: { account: string; token: string; connect: () => Promise<Wire>; bridge: (machine: string, endpoints?: object[]) => Promise<Wire> }) => Promise<void>,
) {
  const account = `rows-${crypto.randomUUID().slice(0, 8)}`;
  const { token } = await target.mint(account, "member-a", { device: true });
  const sockets: Wire[] = [];
  const connect = async () => {
    const wire = await Wire.connect(target.url, token);
    sockets.push(wire);
    return wire;
  };
  const bridge = async (machine: string, endpoints: object[] = []) => {
    const wire = await connect();
    await wire.hello({ machine, bridge: true });
    if (endpoints.length) await wire.result("mirror", { endpoints, full: true });
    return wire;
  };
  try {
    await run({ account, token, connect, bridge });
  } finally {
    await Promise.allSettled(sockets.map((socket) => socket.close()));
  }
}

describe.each(targetNames)("%s hub rows", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), 20000);
  afterAll(() => target.stop());

  test("a fresh account shows its human row in list, peers and snapshot", async () => {
    await fixture(target, async ({ account, connect }) => {
      const client = await connect();
      await client.hello({ machine: "desk", claim: { handle: "agent" } });
      const human = { address: `${account}/`, kind: "human", harness: "human", presence: "offline", last_seen: null };
      expect((await rows(client)).find((row) => row.kind === "human")).toMatchObject(human);
      expect((await rows(client, {})).find((row) => row.kind === "human")).toMatchObject(human);
      const { peers } = await client.result<{ peers: Row[] }>("peers", {});
      expect(peers.map((peer) => peer.address)).toContain(`${account}/`);
      const snapshot = await client.result<{ endpoints: Row[] }>("snapshot", {});
      expect(snapshot.endpoints.find((row) => row.kind === "human")).toMatchObject(human);
    });
  });

  test("list filters by harness, kind and presence only, and ignores values outside their sets", async () => {
    await fixture(target, async ({ account, connect, bridge }) => {
      await bridge("alpha", [view("one")]);
      await bridge("beta", [view("two", { harness: "codex" })]);
      const client = await connect();
      await client.hello({ observe: true });
      const addresses = async (params: object) => (await rows(client, { all: true, ...params })).map((row) => row.address).sort();
      const every = [`${account}/`, `${account}/alpha/one`, `${account}/beta/two`];
      expect(await addresses({})).toEqual(every);
      expect(await addresses({ machine: "alpha" })).toEqual(every);
      expect(await addresses({ kind: "system" })).toEqual(every);
      expect(await addresses({ presence: "hibernated" })).toEqual(every);
      expect(await addresses({ harness: 7 })).toEqual(every);
      expect(await addresses({ kind: "agent" })).toEqual(every.slice(1));
      expect(await addresses({ harness: "codex" })).toEqual([`${account}/beta/two`]);
      expect(await addresses({ presence: "offline" })).toEqual([`${account}/`]);
    });
  });

  test("a mirrored timestamp is an RFC 3339 date-time, and anything else is none", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const at = wholeSecondBefore(2 * HOUR);
      const iso = new Date(at).toISOString();
      const pad = (n: number) => String(n).padStart(2, "0");
      const shifted = new Date(at + 2 * HOUR).toISOString().slice(0, 19);
      const read: Record<string, string> = {
        zulu: iso,
        lower: iso.replace("T", "t").replace("Z", "z"),
        nanos: iso.replace(".000Z", ".000999999Z"),
        offset: `${shifted}+02:00`,
      };
      const none: Record<string, string> = {
        date: iso.slice(0, 10),
        local: iso.slice(0, 19),
        space: iso.replace("T", " "),
        english: new Date(at).toUTCString(),
        leap: "2016-12-31T23:59:60Z",
        feb30: `${new Date(at).getUTCFullYear()}-02-30T00:00:00Z`,
        hours: `${iso.slice(0, 11)}24:00:00Z`,
        bare: `${iso.slice(0, 19)}+${pad(2)}00`,
        garbage: "yesterday",
      };
      const views = Object.entries({ ...read, ...none }).map(([handle, stamp]) => view(handle, { presence: "offline", last_seen: stamp, active_at: stamp }));
      const watcher = await bridge("beta");
      await bridge("alpha", views);
      const listed = new Map((await rows(watcher)).map((row) => [row.address, row]));
      for (const handle of Object.keys(read)) {
        expect([handle, listed.get(`${account}/alpha/${handle}`)?.last_seen]).toEqual([handle, iso]);
        expect([handle, listed.get(`${account}/alpha/${handle}`)?.active_at]).toEqual([handle, iso]);
      }
      for (const handle of Object.keys(none)) {
        expect([handle, listed.get(`${account}/alpha/${handle}`)?.last_seen]).toEqual([handle, null]);
        expect([handle, (listed.get(`${account}/alpha/${handle}`)?.active_at as string) > iso]).toEqual([handle, true]);
      }
    });
  });

  test("machines_rm retires the machine's rows and keeps the messages they sent and read", async () => {
    await fixture(target, async ({ account, connect, bridge }) => {
      const alpha = await bridge("alpha", [view("x"), view("y"), { address: "local/", kind: "human", presence: "online" }]);
      const client = await connect();
      await client.hello({ machine: "desk", claim: { handle: "agent" } });
      const x = (await rows(client)).find((row) => row.address === `${account}/alpha/x`)!;
      const human = (await rows(client)).find((row) => row.address === `${account}/alpha/`)!;
      await alpha.result("subscribe", { after: 0 });
      const read = await client.result<{ id: string }>("send", { to: "alpha/x", body: "read" });
      const unread = await client.result<{ id: string }>("send", { to: "alpha/y", body: "unread" });
      const asked = await client.result<{ id: string }>("ask", { to: "alpha/y", body: "question" });
      const pushed = await waitFor(() => alpha.notifications("deliver").find((d) => (d.message as { id: string }).id === read.id), "delivery");
      await alpha.result("ack", { seqs: [pushed.seq] });
      const sent = await alpha.result<{ id: string }>("forward", { from: "x", params: { to: "desk/agent", body: "from x" } });
      const said = await alpha.result<{ id: string }>("forward", { from: "", params: { to: "desk/agent", body: "from the machine's human" } });
      expect(await client.result("machines_rm", { name: "alpha" })).toEqual({ removed: "alpha", endpoints: 3 });
      const gone = `${account}/_gone_${x.id}`;
      const receipts = await client.result<{ recipients: { address: string; read_at: string | null }[] }>("receipts", { id: read.id });
      expect(receipts.recipients).toHaveLength(1);
      expect(receipts.recipients[0]).toMatchObject({ address: gone });
      expect(receipts.recipients[0]!.read_at).not.toBeNull();
      expect(await failure(client, "receipts", { id: unread.id })).toBe("not_found");
      expect((await client.result<{ recipients: unknown[] }>("receipts", { id: asked.id })).recipients).toEqual([]);
      const { messages } = await client.result<{ messages: { id: string; from: { address: string } }[] }>("inbox", {});
      expect(messages.find((m) => m.id === sent.id)?.from.address).toBe(gone);
      expect(messages.find((m) => m.id === said.id)?.from.address).toBe(`${account}/_gone_${human.id}`);
      expect((await rows(client)).map((row) => row.address).filter((address) => address.includes("alpha") || address.includes("_gone_"))).toEqual([]);
      expect(await failure(client, "send", { to: "alpha/x", reply_to: sent.id, body: "back" })).toBe("not_found");
      const again = await bridge("alpha", [view("x")]);
      expect(await again.result("subscribe", { after: 0 })).toMatchObject({ replayed: 0 });
      const fresh = (await rows(client)).find((row) => row.address === `${account}/alpha/x`)!;
      expect(fresh.id).not.toBe(x.id);
    });
  });

  test("a rename onto a handle a row keeps is dropped, and links follow a swap by id unless the delta names them", async () => {
    await fixture(target, async ({ account, connect, bridge }) => {
      const alpha = await bridge("alpha", [view("a"), view("b"), view("c"), view("x"), view("y")]);
      await bridge("beta", [view("kid", { parent_addr: "alpha/x" })]);
      const client = await connect();
      await client.hello({ observe: true });
      const ids = async () => new Map((await rows(client)).map((row) => [row.address, row.id]));
      const before = await ids();
      expect(await alpha.result("mirror", { endpoints: [view("b", { was: "a" }), view("c", { was: "b" })], full: false })).toHaveProperty("changed");
      const chained = await ids();
      for (const handle of ["a", "b", "c"]) expect(chained.get(`${account}/alpha/${handle}`)).toBe(before.get(`${account}/alpha/${handle}`));
      await alpha.result("mirror", {
        endpoints: [view("y", { was: "x" }), view("x", { was: "y" }), view("own", { parent_addr: "alpha/x" })],
        full: false,
      });
      const listed = new Map((await rows(client)).map((row) => [row.address, row]));
      expect(listed.get(`${account}/alpha/y`)?.id).toBe(before.get(`${account}/alpha/x`));
      expect(listed.get(`${account}/beta/kid`)?.parent).toBe(`${account}/alpha/y`);
      expect(listed.get(`${account}/alpha/own`)?.parent).toBe(`${account}/alpha/x`);
      await alpha.result("mirror", { endpoints: [view("moved", { was: "c" }), view("c")], full: false });
      const reused = await ids();
      expect(reused.get(`${account}/alpha/moved`)).toBe(before.get(`${account}/alpha/c`));
      expect(reused.get(`${account}/alpha/c`)).toBeDefined();
      expect(reused.get(`${account}/alpha/c`)).not.toBe(before.get(`${account}/alpha/c`));
    });
  });

  test("a client that releases its own machine no longer acts as its endpoint", async () => {
    await fixture(target, async ({ connect }) => {
      const client = await connect();
      await client.hello({ machine: "desk", claim: { handle: "agent" } });
      expect(await client.result("machines_rm", { name: "desk" })).toEqual({ removed: "desk", endpoints: 1 });
      expect(await failure(client, "whoami", {})).toBe("unauthorized");
      expect(await failure(client, "send", { to: "desk/agent", body: "still here?" })).toBe("unauthorized");
    });
  });

  test("a local event with no known recipient records nothing and counts as no one's activity", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const old = new Date(Date.now() - 2 * HOUR).toISOString();
      const alpha = await bridge("alpha", [view("sender", { presence: "offline", last_seen: old, active_at: old })]);
      expect(await alpha.result("local_events", { events: [{ kind: "message", at: Date.now(), from: "sender", to: ["nobody"] }] })).toEqual({ recorded: 0 });
      const listed = await rows(alpha, {});
      expect(listed.map((row) => row.address)).not.toContain(`${account}/alpha/sender`);
      expect((await rows(alpha, { historic: true })).find((row) => row.address === `${account}/alpha/sender`)).toMatchObject({ historic: true });
    });
  });

  test("a bridge that closes with nothing to change sends the others no endpoints delta", async () => {
    await fixture(target, async ({ bridge }) => {
      const beta = await bridge("beta");
      const alpha = await bridge("alpha", [view("idle", { presence: "offline" })]);
      await rows(beta);
      const before = beta.notifications("endpoints").length;
      await alpha.close();
      await Bun.sleep(300);
      await rows(beta);
      const after = (beta.notifications("endpoints") as Announcement[]).slice(before);
      expect(after.filter((frame) => frame.machine === "alpha" && !frame.full && !frame.endpoints.length)).toEqual([]);
    });
  });

  test("the credential scanner reads a mirrored view's and a claim's free text, not every member", async () => {
    await fixture(target, async ({ connect, bridge }) => {
      const alpha = await bridge("alpha");
      expect(await alpha.result("mirror", { endpoints: [view("extra", { note: secret, session_ref: secret })], full: false })).toEqual({ changed: 1 });
      expect(await failure(alpha, "mirror", { endpoints: [view("model", { model: secret })], full: false })).toBe("secret_refused");
      expect(await failure(alpha, "mirror", { endpoints: [view("labelled", { labels: { key: secret } })], full: false })).toBe("secret_refused");
      const client = await connect();
      expect(await failure(client, "hello", { protocol: "scp/1", machine: "desk", claim: { handle: "agent", cwd: `/work/${secret}` } })).toBe("secret_refused");
      expect(await client.hello({ machine: "desk", claim: { handle: "agent", session_ref: secret } })).toHaveProperty("token");
    });
  });

  test("snapshot carries 50 activity rows by default and 1 to 1000 on request; watch carries 20", async () => {
    await fixture(target, async ({ connect, bridge }) => {
      const alpha = await bridge("alpha", [view("busy")]);
      for (let i = 0; i < 60; i++) await alpha.result("event", { from: "busy", kind: "note", summary: `step ${i}` });
      const client = await connect();
      await client.hello({ observe: true });
      const activity = async (method: string, params: object) => (await client.result<{ activity: unknown[] }>(method, params)).activity.length;
      expect(await activity("snapshot", {})).toBe(50);
      expect(await activity("snapshot", { activity: 0 })).toBe(1);
      expect(await activity("snapshot", { activity: 2.7 })).toBe(2);
      expect(await activity("snapshot", { activity: 55 })).toBe(55);
      expect(await activity("watch", { activity: 55 })).toBe(20);
    });
  });

  test("inbox reads at least one message whatever the limit", async () => {
    await fixture(target, async ({ connect }) => {
      const client = await connect();
      await client.hello({ machine: "desk", claim: { handle: "agent" } });
      const sender = await connect();
      await sender.hello({ machine: "desk", claim: { handle: "sender" } });
      for (const body of ["one", "two"]) await sender.result("send", { to: "desk/agent", body });
      expect((await client.result<{ messages: unknown[] }>("inbox", { limit: 0 })).messages).toHaveLength(1);
      expect((await client.result<{ messages: unknown[] }>("inbox", { limit: -3 })).messages).toHaveLength(1);
      expect((await client.result<{ messages: unknown[] }>("inbox", { limit: 500 })).messages).toHaveLength(2);
    });
  });

  test("a hello names one role, and a resume is a token", async () => {
    await fixture(target, async ({ connect }) => {
      for (const params of [
        { machine: "desk", claim: { handle: "agent" }, resume: "kre_unknown" },
        { machine: "desk", human: true, tty: true, bridge: true },
        { machine: "desk", human: true, tty: true, claim: { handle: "agent" } },
        { machine: "desk", bridge: true, resume: "kre_unknown" },
        { machine: "desk", resume: 7 },
      ]) {
        const wire = await connect();
        expect([params, await failure(wire, "hello", { protocol: "scp/1", ...params })]).toEqual([params, "invalid_params"]);
      }
    });
  });

  test("426 and 405 answer a JSON error with a message", async () => {
    await fixture(target, async ({ token }) => {
      const headers = { authorization: `Bearer ${token}` };
      const ws = await fetch(`${target.url}/v1/relay/ws`, { headers });
      expect(ws.status).toBe(426);
      expect(await ws.json()).toEqual({ error: "upgrade_required", message: expect.any(String) });
      const rpc = await fetch(`${target.url}/v1/relay/rpc`, { headers });
      expect(rpc.status).toBe(405);
      expect(await rpc.json()).toEqual({ error: "method_not_allowed", message: expect.any(String) });
    });
  });

  test("a binary frame is refused and the socket stays open", async () => {
    await fixture(target, async ({ connect }) => {
      const client = await connect();
      await client.hello({ machine: "desk", claim: { handle: "agent" } });
      client.ws.send(new TextEncoder().encode(JSON.stringify({ jsonrpc: "2.0", id: 99, method: "whoami", params: {} })));
      const refused = await waitFor(() => client.frames.find((frame) => frame.id === null && frame.error), "binary refusal");
      expect(refused.error).toMatchObject({ code: -32600, data: { code: "invalid_params" } });
      expect(await client.result("whoami", {})).toHaveProperty("address");
      expect(client.frames.find((frame) => frame.id === 99)).toBeUndefined();
    });
  });
});
