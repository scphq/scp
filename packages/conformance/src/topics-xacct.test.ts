import { describe, expect, test } from "bun:test";
import { type Delivered, delivered, forward, scenario, view } from "./scenarios";
import { enabled, hostedOmits, targetNames, waitFor } from "./targets";
import type { Wire } from "./wire";

/** the hubs that serve topics to contacts so far; the others list the scenarios as todo */
const topicHubs = new Set(["ts", "rust-sqlite", "rust-pg"]);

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

  test("a contact subscriber's cursor follows publishes, one subscriber's fresh incarnation leaves another's mail, and a machine without topics subscribes to none", async () => {
    await scenario(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, endpoints: object[], topics = true) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, ...(topics ? { topics: true } : {}) });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const a = await bridge("a", "alpha", [view("source")]);
      const b = await bridge("b", "beta", [view("t1"), view("t2")]);
      const old = await bridge("b", "old", [view("legacy")], false);
      await target.contact("invite", "a", "b");
      await target.contact("accept", "b", "a");
      await ok(a, "source", "topic_create", { topic: "a/#s", open: "all", subscribe: false });
      expect(await code(old, "legacy", "subscribe", { topic: "a/#s" })).toBe("invalid_params");
      await ok(b, "t1", "subscribe", { topic: "a/#s" });
      await ok(b, "t2", "subscribe", { topic: "a/#s" });
      const sent = await ok<Published & { seq: number }>(a, "source", "publish", { topic: "a/#s", body: "shared" });
      expect(sent).toMatchObject({ reached: 2 });
      expect(await ok(b, "t2", "subscribe", { topic: "a/#s" })).toMatchObject({ cursor: sent.seq });
      await b.result("mirror", { endpoints: [view("t1", { incarnation: "t1.2" })], full: false });
      await b.close();
      const back = await bridge("b", "beta", [view("t1", { incarnation: "t1.2" }), view("t2")]);
      await waitFor(() => (back.notifications("deliver") as Delivered[]).find((d) => d.message.id === sent.id && d.endpoint === "beta/t2"), "t2's delivery");
      await old.close();
      await back.close();
    });
  });

  test("one publish to 100 contact subscribers of one machine arrives whole and keeps its bridge", async () => {
    await scenario(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, endpoints: object[]) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, topics: true });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const handles = Array.from({ length: 100 }, (_, i) => `t${i}`);
      const a = await bridge("a", "alpha", [view("source")]);
      const b = await bridge(
        "b",
        "beta",
        handles.map((h) => view(h)),
      );
      await target.contact("invite", "a", "b");
      await target.contact("accept", "b", "a");
      await ok(a, "source", "topic_create", { topic: "a/#burst", open: "all", subscribe: false });
      for (const h of handles) await ok(b, h, "subscribe", { topic: "a/#burst" });
      const sent = await ok<Published>(a, "source", "publish", { topic: "a/#burst", body: "burst" });
      expect(sent).toMatchObject({ reached: 100, queued: 0, refused: 0 });
      await waitFor(() => (b.notifications("deliver") as Delivered[]).filter((d) => d.message.id === sent.id).length === 100, "every delivery");
      expect((await b.call("subscribe", { after: 0 })).error).toBeUndefined();
    });
  }, 60000);

  test("a contact subscription follows the subscriber's id through a rename, and a new agent on the old handle has its own", async () => {
    await scenario(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, endpoints: object[], topics = true) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, ...(topics ? { topics: true } : {}) });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const a = await bridge("a", "alpha", [view("source")]);
      const b = await bridge("b", "beta", [view("target")]);
      await target.contact("invite", "a", "b");
      await target.contact("accept", "b", "a");
      await ok(a, "source", "topic_create", { topic: "a/#r", open: "all", subscribe: false });
      await ok(b, "target", "subscribe", { topic: "a/#r" });
      await b.result("mirror", { endpoints: [view("renamed", { was: "target" })], full: false });
      await ok(b, "renamed", "mute", { topic: "a/#r", muted: true });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#r", body: "muted" })).toMatchObject({ reached: 0, refused: 0 });
      await b.result("mirror", { endpoints: [view("target", { incarnation: "fresh.1" })], full: false });
      await ok(b, "target", "subscribe", { topic: "a/#r" });
      const sent = await ok<Published>(a, "source", "publish", { topic: "a/#r", body: "one", client_id: "c1" });
      expect(sent).toMatchObject({ reached: 1, refused: 0 });
      expect((await delivered(b, sent.id)).endpoint).toBe("beta/target");
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#r", body: "one", client_id: "c1" })).toMatchObject({ reached: 1, duplicate: true });
      expect(await ok(b, "renamed", "unsubscribe", { topic: "a/#r" })).toEqual({ unsubscribed: true });
      expect((await ok<{ topics: { subscribers: number }[] }>(a, "source", "topics", { topic: "a/#r" })).topics).toMatchObject([{ subscribers: 1 }]);
      await b.close();
      const legacy = await bridge("b", "beta", [view("target"), view("renamed")], false);
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#r", body: "old bridge" })).toMatchObject({ reached: 0, refused: 1 });
      await legacy.close();
    });
  });

  test("each contact account has its own counters, so one publish reaches subscribers of two accounts under a limit of one", async () => {
    await scenario(
      name,
      async ({ target, connect }) => {
        const bridge = async (account: string, machine: string, endpoints: object[]) => {
          const wire = await connect(account);
          await wire.hello({ machine, bridge: true, topics: true });
          await wire.result("mirror", { endpoints, full: true });
          await wire.result("subscribe", { after: 0 });
          return wire;
        };
        const a = await bridge("a", "alpha", [view("source")]);
        const b = await bridge("b", "beta", [view("target")]);
        const c = await bridge("c", "gamma", [view("target")]);
        for (const peer of ["b", "c"]) {
          await target.contact("invite", "a", peer);
          await target.contact("accept", peer, "a");
        }
        await ok(a, "source", "topic_create", { topic: "a/#two", open: "all", subscribe: false });
        await ok(b, "target", "subscribe", { topic: "a/#two" });
        await ok(c, "target", "subscribe", { topic: "a/#two" });
        expect(await ok<Published>(a, "source", "publish", { topic: "a/#two", body: "both" })).toMatchObject({ reached: 2, refused: 0 });
      },
      { contactPerMinute: 1 },
    );
  });

  test("narrowing and reopening a topic drops contact subscriptions, a gone subscriber is dropped, and a retry answers the final counts", async () => {
    await scenario(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, endpoints: object[]) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, topics: true });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const a = await bridge("a", "alpha", [view("source")]);
      const b = await bridge("b", "beta", [view("target")]);
      const lab = await bridge("b", "lab", [view("visitor")]);
      await target.contact("invite", "a", "b");
      await target.contact("accept", "b", "a");
      await ok(a, "source", "topic_create", { topic: "a/#n", open: "all", subscribe: false });
      await ok(b, "target", "subscribe", { topic: "a/#n" });
      await ok(a, "source", "topic_open", { topic: "a/#n", to: "org" });
      await ok(a, "source", "topic_open", { topic: "a/#n", to: "all" });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#n", body: "x" })).toMatchObject({ reached: 0, refused: 0 });
      await ok(b, "target", "subscribe", { topic: "a/#n" });
      await ok(lab, "visitor", "subscribe", { topic: "a/#n" });
      const first = await ok<Published>(a, "source", "publish", { topic: "a/#n", body: "y", client_id: " c2 " });
      expect(first).toMatchObject({ reached: 2 });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#n", body: "y", client_id: " c2 " })).toMatchObject({ reached: 2, duplicate: true });
      const owner = await connect("b");
      await owner.hello({ machine: "console", observe: true });
      await owner.result("machines_rm", { name: "lab" });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#n", body: "z" })).toMatchObject({ reached: 1, refused: 1 });
      expect((await ok<{ topics: { subscribers: number }[] }>(a, "source", "topics", { topic: "a/#n" })).topics).toMatchObject([{ subscribers: 1 }]);
    });
  });

  test("a muted contact subscriber its hub no longer has is dropped by the next publish", async () => {
    await scenario(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, endpoints: object[]) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, topics: true });
        await wire.result("mirror", { endpoints, full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const a = await bridge("a", "alpha", [view("source")]);
      const b = await bridge("b", "beta", [view("target")]);
      const den = await bridge("b", "den", [view("quiet")]);
      await target.contact("invite", "a", "b");
      await target.contact("accept", "b", "a");
      await ok(a, "source", "topic_create", { topic: "a/#m", open: "all", subscribe: false });
      await ok(b, "target", "subscribe", { topic: "a/#m" });
      await ok(den, "quiet", "subscribe", { topic: "a/#m" });
      await ok(den, "quiet", "mute", { topic: "a/#m", muted: true });
      const owner = await connect("b");
      await owner.hello({ machine: "console", observe: true });
      await owner.result("machines_rm", { name: "den" });
      expect(await ok<Published>(a, "source", "publish", { topic: "a/#m", body: "x" })).toMatchObject({ reached: 1, refused: 0 });
      expect((await ok<{ topics: { subscribers: number }[] }>(a, "source", "topics", { topic: "a/#m" })).topics).toMatchObject([{ subscribers: 1 }]);
    });
  });
});
