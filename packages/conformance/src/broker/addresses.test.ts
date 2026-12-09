import { expect } from "bun:test";
import { brokerSuite, test } from "./suite";
import { waitFor } from "../targets";
import { refusal } from "./wire";

type Sent = { deliveries: { address: string }[] };
type View = { address: string; parent?: string | null };

brokerSuite("broker addresses", (start) => {
  test("a connection whose hello does not announce local_addresses reads every local address as me/, free text as written", async () => {
    const broker = await start();
    const lead = await broker.agent("lead");
    const legacy = await broker.wire();
    const hello = await legacy.request<{ endpoint: View }>("hello", { protocol: "scp/1", capabilities: [], claim: { handle: "old", harness: "codex" } });
    expect(hello.endpoint.address).toBe("me/old");
    expect(await legacy.request("whoami")).toMatchObject({ address: "me/old" });
    const listed = await legacy.request<{ endpoints: View[] }>("list", { all: true });
    expect(listed.endpoints.map((e) => e.address).sort()).toEqual(["me/", "me/lead", "me/old"]);
    const sent = await legacy.request<Sent>("send", { to: "local/lead", body: "local/lead" });
    expect(sent.deliveries.map((d) => d.address)).toEqual(["me/lead"]);
    const inbox = await lead.request<{ messages: { from: { address: string }; body: { text: string } }[] }>("inbox");
    expect(inbox.messages[0]).toMatchObject({ from: { address: "local/old" }, body: { text: "local/lead" } });
    await lead.request("send", { to: "me/old", body: "back to local/old" });
    const back = await legacy.request<{ messages: { from: { address: string }; body: { text: string } }[] }>("inbox");
    expect(back.messages[0]).toMatchObject({ from: { address: "me/lead" }, body: { text: "back to local/old" } });
    legacy.raw(`${JSON.stringify({ jsonrpc: "2.0", id: "local/lead", method: "whoami", params: {} })}\n`);
    await waitFor(() => legacy.frames.find((frame) => frame.id === "local/lead"), "a response under the request's own id");
    const fresh = await broker.agent("fresh");
    expect(await refusal(fresh.request("hello", { protocol: "scp/1", capabilities: [], claim: { handle: "fresh" } }))).toBe("invalid_params");
    expect(await fresh.request("whoami")).toMatchObject({ address: "local/fresh" });
    const observer = await broker.wire();
    await observer.request("hello", { protocol: "scp/1", observe: true });
    expect((await observer.request<{ endpoints: View[] }>("list", { all: true })).endpoints.map((e) => e.address)).toContain("me/lead");
  });

  for (const user of ["local", "me"]) {
    test(`${user}/ names a local endpoint on every method that takes an address, and views render local/`, async () => {
      const broker = await start();
      const at = (handle: string) => `${user}/${handle}`;
      const lead = await broker.agent("lead");
      const worker = await broker.agent("worker");
      const human = await broker.human();
      expect([lead.address, worker.address]).toEqual(["local/lead", "local/worker"]);

      const sent = await lead.request<Sent>("send", { to: [at("worker"), `${user}/`], body: "hi" });
      expect(sent.deliveries.map((d) => d.address)).toEqual(["local/worker", "local/"]);
      const asked = await lead.request<{ id: string }>("ask", { to: at("worker"), body: "q?", wait_s: 0 });
      expect(asked.id).toBeString();
      const inbox = await worker.request<{ messages: { from: { address: string; user: string }; to: string }[] }>("inbox");
      expect(inbox.messages[0]!.from).toMatchObject({ address: "local/lead", user: "local" });

      expect(await human.request("why", { from: at("lead"), to: at("worker") })).toMatchObject({ allowed: true });
      expect(await human.request("policy_check", { from: at("lead"), to: at("worker") })).toMatchObject({ allowed: true });

      expect(await human.request<View>("rules", { endpoint: at("worker") })).toMatchObject({ address: "local/worker" });
      expect(await human.request<View>("rules_set", { endpoint: at("worker"), scope: "tree" })).toMatchObject({ address: "local/worker" });

      await human.request("group", { action: "create", name: "crew" });
      await human.request("group", { action: "add", name: "crew", endpoint: at("worker") });
      expect(await human.request("group", { action: "show", name: "crew" })).toMatchObject({ members: ["local/worker"] });

      await human.request("peek_set", { endpoint: at("worker"), level: "on" });
      expect(await human.request("peek", { endpoint: at("worker") })).toMatchObject({ endpoint: "local/worker" });

      const adopted = await human.request<{ endpoint: View; parent: string }>("adopt", { endpoint: at("worker"), parent: at("lead") });
      expect(adopted.parent).toBe("local/lead");
      expect(await human.request("unlink", { endpoint: at("worker") })).toMatchObject({ endpoint: { address: "local/worker" }, parent: "local/lead" });

      const kid = await broker.agent("kid", "codex", {}, { under: at("lead") });
      expect(kid.hello.endpoint).toMatchObject({ address: "local/kid", parent: "local/lead" });
      await human.request("rename", { endpoint: at("kid"), handle: "kid2" });
      expect(await human.request<View>("rules", { endpoint: at("kid2") })).toMatchObject({ address: "local/kid2" });
      await human.request("leave", { endpoint: at("kid2") });

      const topics = lead.hello.capabilities.includes("topics");
      expect(await refusal(lead.request("send", { to: at("#news"), body: "x" }))).toBe(topics ? "invalid_params" : "not_found");
    });
  }
});
