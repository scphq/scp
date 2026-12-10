import { expect } from "bun:test";
import { waitFor } from "../targets";
import { brokerSuite, test } from "./suite";
import type { BrokerWire } from "./wire";

/** the title marker whose change the broker's own write refuses (`SCP_TEST_HOST_WRITE_FAILS`) after the engine's work */
const MARKER = "host-write-fails";

type Frame = { method?: string; params?: { event?: { type: string; summary: string } } };
type Message = { obj?: { item: string; type: string }; body: { text: string } };

const objFrames = (wire: BrokerWire) => (wire.frames as Frame[]).filter((f) => f.method === "obj");
const inbox = async (wire: BrokerWire) => (await wire.request<{ messages: Message[] }>("inbox")).messages;

brokerSuite("broker objectives host write", (start) => {
  test("a change whose host write fails after the engine's work sends no message and no frame, and leaves nothing", async () => {
    const broker = await start({ env: { SCP_TEST_HOOKS: "1", SCP_TEST_HOST_WRITE_FAILS: MARKER } });
    const human = await broker.human();
    const alice = await broker.agent("alice", "codex");
    await human.request("obj_space_create", { slug: "alpha", key: "ALP", name: "Alpha" });
    await human.request("obj_space_member", { space: "local/alpha", principal: "local/alice", role: "member" });
    const watcher = await broker.human();
    for (const wire of [alice, watcher]) await wire.request("obj_watch", {});

    const failed = await human.request("obj_create", { space: "alpha", kind: "issue", title: `refused ${MARKER}`, agent: "local/alice" }).then(
      () => "ok",
      (e: { code?: string }) => e.code ?? "error",
    );
    expect(failed).toBe("unavailable");

    await human.request("obj_create", { space: "alpha", kind: "issue", title: "kept", agent: "local/alice" });
    await waitFor(() => objFrames(watcher).some((f) => f.params?.event?.summary.includes("kept")), "the kept change's frame");
    await waitFor(async () => (await inbox(alice)).some((m) => m.obj?.type === "assigned"), "the kept change's message");

    expect(JSON.stringify(objFrames(watcher))).not.toContain(MARKER);
    expect(JSON.stringify(objFrames(alice))).not.toContain(MARKER);
    expect((await inbox(alice)).filter((m) => m.obj?.type === "assigned").length).toBe(1);
    const items = await human.request<{ items: { title: string }[] }>("obj_items", { space: "alpha" });
    expect(items.items.map((i) => i.title)).toEqual(["kept"]);
  });

  test("the marker alone, without the test hooks opt-in, refuses nothing", async () => {
    const broker = await start({ env: { SCP_TEST_HOST_WRITE_FAILS: MARKER } });
    const human = await broker.human();
    await human.request("obj_space_create", { slug: "alpha", key: "ALP", name: "Alpha" });
    await human.request("obj_create", { space: "alpha", kind: "issue", title: `kept ${MARKER}` });
    const items = await human.request<{ items: { title: string }[] }>("obj_items", { space: "alpha" });
    expect(items.items.map((i) => i.title)).toEqual([`kept ${MARKER}`]);
  });
});
