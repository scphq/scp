import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { enabled, ProcessTarget, targetNames } from "./targets";
import { externalCases } from "./objectives/external-cases";
import { removedCases } from "./objectives/removed-cases";
import { Wire } from "./wire";

/** the hubs that serve objectives */
const objectiveHubs = new Set(["ts", "hosted", "rust-sqlite", "rust-pg", "docker"]);

type Delivery = { seq: number; endpoint: string; message: { id: string; via?: string; obj?: { item: string; type: string }; body: { text: string } } };

const view = (handle: string, extra: object = {}) => ({
  address: `me/${handle}`,
  kind: "agent",
  harness: "cli",
  model: null,
  cwd: null,
  labels: {},
  status: null,
  presence: "online",
  last_seen: "2026-01-01T00:00:00.000Z",
  title: null,
  wake: null,
  tree: handle,
  parent_ep: null,
  parent_addr: null,
  depth: 0,
  rules: null,
  caps: null,
  incarnation: `${handle}.1`,
  ...extra,
});
const human = {
  address: "me/",
  kind: "human",
  harness: null,
  model: null,
  cwd: null,
  labels: {},
  status: null,
  presence: "online",
  last_seen: null,
  title: null,
  wake: null,
};

async function fixture(
  target: ProcessTarget,
  run: (f: {
    account: string;
    bridge: (machine: string, endpoints: object[], objectives?: boolean, chatSync?: boolean, sources?: boolean) => Promise<Wire>;
  }) => Promise<void>,
) {
  const account = `obj-${crypto.randomUUID().slice(0, 8)}`;
  const { token } = await target.mint(account, "member-a", { device: true });
  const sockets: Wire[] = [];
  const bridge = async (machine: string, endpoints: object[], objectives = true, chatSync = false, sources = false) => {
    const wire = await Wire.connect(target.url, token);
    sockets.push(wire);
    const hello = await wire.hello({
      machine,
      bridge: true,
      topics: true,
      ...(objectives ? { objectives: true } : {}),
      ...(chatSync ? { chat_sync: true } : {}),
      ...(sources ? { chat_sources: true } : {}),
    });
    if (chatSync && objectives) expect(hello.chat_sync).toBe(true);
    else expect(hello).not.toHaveProperty("chat_sync");
    if (sources && objectives && !target.name.startsWith("rust-")) expect(hello.chat_sources).toBe(true);
    else expect(hello).not.toHaveProperty("chat_sources");
    expect(hello.capabilities).toContain("objectives");
    if (endpoints.length) await wire.result("mirror", { endpoints, full: true });
    if (!chatSync) await wire.result("subscribe", { after: 0 });
    return wire;
  };
  try {
    await run({ account, bridge });
  } finally {
    await Promise.allSettled(sockets.map((socket) => socket.close()));
  }
}

const obj = (wire: Wire, from: string, method: string, params: object) => wire.result<Record<string, unknown>>("obj_forward", { from, method, params });

describe.each(targetNames)("%s hub objectives", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (!objectiveHubs.has(name)) {
    test.todo("objectives on this hub");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start(), 20000);
  afterAll(() => target.stop());

  test("a machine's human acts as its member, an agent works through its bridge, and objectives messages reach only bridges that serve them", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [human, view("boss")]);
      const b = await bridge("b", [view("old")], false);
      const space = await obj(a, "", "obj_space_create", { slug: "scp", key: "SCP" });
      expect(space).toMatchObject({ address: `${account}/scp`, role: "admin" });
      await obj(a, "", "obj_space_member", { space: `${account}/scp`, principal: `${account}/a/boss`, role: "member" });
      await obj(a, "", "obj_space_member", { space: `${account}/scp`, principal: `${account}/b/old`, role: "member" });
      const made = await obj(a, "boss", "obj_create", { space: `${account}/scp`, kind: "issue", title: "work" });
      expect(made).toMatchObject({ short_id: "SCP-1", address: `${account}/scp/SCP-1` });
      await obj(a, "", "obj_update", { item: "SCP-1", set: { owner: "me", agent: `${account}/b/old` } });
      await obj(a, "", "obj_create", { space: `${account}/scp`, kind: "issue", title: "yours", agent: `${account}/a/boss` });
      const mine = (a.notifications("deliver") as Delivery[]).filter((d) => d.message.obj);
      expect(mine.map((d) => [d.endpoint, d.message.via, d.message.obj?.type])).toContainEqual(["a/boss", `${account}/#obj.scp.2`, "assigned"]);
      expect((b.notifications("deliver") as Delivery[]).filter((d) => d.message.obj)).toEqual([]);
      const refused = (await a.call("obj_forward", {
        from: "boss",
        method: "obj_space_update",
        params: { space: `${account}/scp`, set: { access: "org_write" } },
      })) as {
        error?: { data?: { code?: string } };
      };
      expect(refused.error?.data?.code).toBe("scope_refused");
    });
  });

  if (name.startsWith("rust-")) {
    test("chat sources are not echoed by a hub without source reports", async () => {
      await fixture(target, async ({ bridge }) => {
        await bridge("desk", [human], true, true, true);
      });
    });
  }

  test.skipIf(name !== "ts" && name !== "hosted")("chat sources are private, independent of sync and required on the reporting link", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const owner = await bridge("desk", [human], true, true);
      await owner.result("watch");
      const laptop = await bridge("laptop", [view("worker", { harness: "claude-code" })], true, false, true);
      const agent = `${account}/laptop/worker`;
      const space = `${account}/scp`;
      await obj(owner, "", "obj_space_create", { slug: "scp", key: "SCP" });
      await obj(owner, "", "obj_space_member", { space, principal: agent, role: "member" });
      const { id: item } = await obj(owner, "", "obj_create", { space, agent, kind: "issue", title: "work" });
      const attempt = async (mode?: string) =>
        (await owner.call("obj_forward", { from: "", method: "obj_chat_start", params: { item, mode } })).error?.data.code;
      const mirror = (chat_source?: unknown) => laptop.result("mirror", { endpoints: [view("worker", { harness: "claude-code", chat_source })] });
      expect(await attempt()).toBe("unavailable");
      await mirror(null);
      expect(await attempt()).toBe("invalid_params");
      const report = { rev: "af".repeat(16), harness: "codex", modes: ["seeded"] };
      expect(await mirror(report)).toEqual({ changed: 0 });
      expect(await attempt("fork")).toBe("invalid_params");
      const chat = await obj(owner, "", "obj_chat_start", { item });
      expect(chat).toMatchObject({ state: "starting", mode: "seeded", harness: report.harness });
      await mirror();
      expect(await attempt()).toBe("unavailable");
      expect(laptop.notifications("obj_chat")).toMatchObject([{ chat: chat.id, mode: "seeded", source_rev: report.rev }]);
      expect((await laptop.call("obj_chat_sync", { chats: [] })).error?.data.code).toBe("method_not_found");
      expect(owner.notifications("endpoints").length).toBeGreaterThan(0);
      expect(JSON.stringify([chat, owner.notifications("endpoints"), owner.notifications("fleet")])).not.toMatch(/chat_source|source_rev|afafafafafaf/);
    });
  });

  test("a relinked bridge reconciles a stop committed while disconnected", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const owner = await bridge("desk", [human]);
      const endpoints = [view("worker", { harness: "codex" })];
      const laptop = await bridge("laptop", endpoints, true, true);
      await laptop.result("subscribe", { after: 0 });
      const agent = `${account}/laptop/worker`;
      const space = `${account}/scp`;
      await obj(owner, "", "obj_space_create", { slug: "scp", key: "SCP" });
      await obj(owner, "", "obj_space_member", { space, principal: agent, role: "member" });
      const item = await obj(owner, "", "obj_create", { space, agent, kind: "issue", title: "work" });
      const chat = await obj(owner, "", "obj_chat_start", { item: item.id });
      const method = "obj_chat_sync";
      const params = { chats: [{ chat: chat.id, endpoint: chat.endpoint }] };
      expect(await laptop.result(method, params)).toEqual({ states: ["starting"] });
      expect(laptop.notifications("obj_chat")).toMatchObject([{ chat: chat.id, chat_endpoint: chat.endpoint }]);
      expect((await owner.call(method, params)).error?.data.code).toBe("method_not_found");
      expect((await laptop.call("obj_forward", { from: "worker", method, params })).error?.data.code).toBe("method_not_found");
      await laptop.close();
      expect(await obj(owner, "", "obj_chat_end", { chat: chat.id })).toMatchObject({ state: "ended" });
      const back = await bridge("laptop", endpoints, true, true);
      expect(await back.result(method, params)).toEqual({ states: ["stop"] });
      await back.result("subscribe", { after: 0 });
      const other = await bridge("other", [], true, true);
      expect(await other.result(method, params)).toEqual({ states: ["unknown"] });
      expect((await back.call(method, { chats: [] })).error?.data.code).toBe("invalid_params");
      expect((await back.call(method, { chats: [...params.chats, ...params.chats] })).error?.data.code).toBe("invalid_params");
      expect((await back.call(method, { chats: Array(65).fill(params.chats[0]) })).error?.data.code).toBe("too_large");
    });
  });

  test("external entries and mirror settings answer alike on every hub and store", async () => {
    await fixture(target, async ({ account, bridge }) => {
      const a = await bridge("a", [human]);
      await obj(a, "", "obj_space_create", { slug: "ext", key: "EXT" });
      await externalCases(async (method, params) => {
        const frame = (await a.call("obj_forward", { from: "", method, params })) as { result?: unknown; error?: { data?: { code?: string } } };
        return frame.error ? { code: frame.error.data?.code ?? "unknown" } : { result: frame.result };
      }, `${account}/ext`);
    });
  });

  for (const removed of removedCases)
    test(removed.name, async () => {
      await fixture(target, async ({ account, bridge }) => {
        const a = await bridge("a", [human]);
        await obj(a, "", "obj_space_create", { slug: "gone", key: "GONE" });
        await removed.run(async (method, params) => {
          const frame = (await a.call("obj_forward", { from: "", method, params })) as { result?: unknown; error?: { data?: { code?: string } } };
          return frame.error ? { code: frame.error.data?.code ?? "unknown" } : { result: frame.result };
        }, `${account}/gone`);
      });
    });
});
