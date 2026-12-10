import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { enabled, ProcessTarget, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

/** the hubs that serve objectives so far; the others list the scenario as todo */
const objectiveHubs = new Set(["ts", "hosted", "rust-sqlite", "rust-pg", "docker"]);

/** the title marker whose change the hub's own write refuses (`SCP_TEST_HOST_WRITE_FAILS`) after the engine's work */
const MARKER = "host-write-fails";

type Delivery = { endpoint: string; message: { obj?: { item: string; type: string }; body: { text: string } } };

const agent = (handle: string) => ({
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

describe.each(targetNames)("%s hub objectives host write", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (!objectiveHubs.has(name)) {
    test.todo("objectives host write on this hub");
    return;
  }
  const target = new ProcessTarget(name);
  beforeAll(() => target.start({}, {}, [], { SCP_TEST_HOOKS: "1", SCP_TEST_HOST_WRITE_FAILS: MARKER }), 20000);
  afterAll(() => target.stop());

  test("a change whose host write fails after the engine's work sends no message and no frame, and leaves nothing", async () => {
    const account = `objw-${crypto.randomUUID().slice(0, 8)}`;
    const { token } = await target.mint(account, "owner", { device: true });
    const wire = await Wire.connect(target.url, token);
    try {
      await wire.hello({ machine: "own", bridge: true, topics: true, objectives: true });
      await wire.result("mirror", { endpoints: [human, agent("alice")], full: true });
      await wire.result("subscribe", { after: 0 });
      const call = <T>(method: string, params: object) => wire.result<T>("obj_forward", { from: "", method, params });
      await call("obj_space_create", { slug: "alpha", key: "ALP" });
      const space = `${account}/alpha`;
      await call("obj_space_member", { space, principal: `${account}/own/alice`, role: "member" });

      const failed = (await wire.call("obj_forward", {
        from: "",
        method: "obj_create",
        params: { space, kind: "issue", title: `refused ${MARKER}`, agent: `${account}/own/alice` },
      })) as { error?: { data?: { code?: string } } };
      expect(failed.error?.data?.code).toBe("unavailable");

      await call("obj_create", { space, kind: "issue", title: "kept", agent: `${account}/own/alice` });
      const assigned = () => (wire.notifications("deliver") as Delivery[]).filter((d) => d.message.obj?.type === "assigned");
      await waitFor(() => assigned().length === 1, "the kept change's message");
      expect(JSON.stringify(wire.notifications("deliver"))).not.toContain(MARKER);
      const items = await call<{ items: { title: string }[] }>("obj_items", { space });
      expect(items.items.map((i) => i.title)).toEqual(["kept"]);
    } finally {
      await wire.close();
    }
  });
});
