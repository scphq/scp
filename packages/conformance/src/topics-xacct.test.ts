import { describe, expect, test } from "bun:test";
import { type Delivered, delivered, forward, scenario, view } from "./scenarios";
import { enabled, hostedOmits, targetNames } from "./targets";
import type { Wire } from "./wire";

/** the hubs that serve topics to contacts so far; the others list the scenarios as todo */
const topicHubs = new Set(["ts"]);

type Published = { id: string; reached: number; queued: number; refused: number };
const topic = (wire: Wire, from: string, method: string, params: object) => wire.call("topic_forward", { from, method, params });
const ok = async <T>(wire: Wire, from: string, method: string, params: object) => {
  const frame = await topic(wire, from, method, params);
  if (frame.error) throw new Error(`${method}: ${JSON.stringify(frame.error)}`);
  return frame.result as T;
};
const code = async (wire: Wire, from: string, method: string, params: object) => (await topic(wire, from, method, params)).error?.data.code;

describe.each(targetNames)("%s topics across accounts", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (name === "hosted") {
    test.skip(hostedOmits.contacts);
    return;
  }
  if (!topicHubs.has(name)) {
    test.todo("contact topics on this hub");
    return;
  }

  test("a contact's agent subscribes to a topic opened to all, gets each publish with via, and its reply passes the publisher's scope", async () => {
    await scenario(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, endpoints: object[]) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, topics: true });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const a = await bridge("a", "alpha", [view("source")]);
      const b = await bridge("b", "beta", [view("target"), view("other")]);
      await target.contact("invite", "a", "b");
      await target.contact("accept", "b", "a");
      await ok(a, "source", "topic_create", { topic: "a/#news", open: "org" });
      expect(await code(b, "target", "subscribe", { topic: "a/#news" })).toBe("not_found");
      await ok(a, "source", "topic_open", { topic: "a/#news", to: "all" });
      expect(await ok(b, "target", "subscribe", { topic: "a/#news" })).toEqual({ topic: "a/#news", cursor: 0, replayed: 0 });
      expect(await code(b, "target", "subscribe", { topic: "a/#news", replay: true })).toBe("invalid_params");
      expect(await code(b, "target", "topic_create", { topic: "a/#mine" })).toBe("not_found");
      const sent = await ok<Published>(a, "source", "publish", { topic: "a/#news", body: "to contacts" });
      expect(sent).toMatchObject({ reached: 1, refused: 0 });
      const incoming = (await delivered(b, sent.id)) as Delivered & { message: { via?: string; to: string } };
      expect(incoming).toMatchObject({
        endpoint: "beta/target",
        message: { via: "a/#news", to: "a/#news", from: { address: "a/alpha/source", auth: "contact", account: "a" }, body: { text: "to contacts" } },
      });
      await a.result("mirror", { endpoints: [view("source", { rules: { in: ["acct:other"] } })], full: false });
      const reply = await forward(b, "a/alpha/source", { reply_to: sent.id, kind: "reply", body: "thanks" }, "target");
      expect((await delivered(a, reply.id)).message).toMatchObject({ reply_to: sent.id, body: { text: "thanks" } });
      await ok(b, "target", "mute", { topic: "a/#news", muted: true });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#news", body: "muted" })).toMatchObject({ reached: 0, refused: 0 });
      await ok(b, "target", "unsubscribe", { topic: "a/#news" });
      await ok(b, "other", "subscribe", { topic: "a/#news" });
      await ok(a, "source", "topic_open", { topic: "a/#news", to: "org" });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#news", body: "narrowed" })).toMatchObject({ reached: 0, refused: 0 });
    });
  });

  test("the allowlist, the direction and each side's scope refuse a contact subscriber", async () => {
    await scenario(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, endpoints: object[]) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, topics: true });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const a = await bridge("a", "alpha", [view("source")]);
      const b = await bridge("b", "beta", [
        view("target"),
        view("child", { depth: 1, parent_ep: "target", tree: "target" }),
        view("closed", { rules: { in: ["acct:other"] } }),
      ]);
      await target.contact("invite", "a", "b");
      await target.contact("accept", "b", "a");
      await ok(a, "source", "topic_create", { topic: "a/#t", open: "all" });
      expect(await code(b, "child", "subscribe", { topic: "a/#t" })).toBe("not_found");
      expect(await code(b, "closed", "subscribe", { topic: "a/#t" })).toBe("not_found");
      await ok(b, "target", "subscribe", { topic: "a/#t" });
      await a.result("mirror", { endpoints: [view("source", { rules: { out: ["acct:other"] } })], full: false });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#t", body: "x" })).toMatchObject({ reached: 0, refused: 1 });
      await a.result("mirror", { endpoints: [view("source", { rules: null })], full: false });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#t", body: "y" })).toMatchObject({ reached: 1, refused: 0 });
      await target.contact("update", "b", "a", { dir: "out" });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#t", body: "z" })).toMatchObject({ reached: 0, refused: 1 });
    });
  });
});
