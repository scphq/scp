import { expect } from "bun:test";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { waitFor } from "../targets";
import { type BrokerFixture, brokerSuite, test } from "./suite";
import { type BrokerWire, refusal } from "./wire";

const key = (pid: number) => `pid:${pid}:Thu-Oct-15-10:00:00-2026`;
const placed = (broker: BrokerFixture, handle: string, pid: number, parents: number[] = []) =>
  broker.agent(handle, "codex", {}, { process: key(pid), lineage: [pid, ...parents].map(key) });

type Message = { seq: number; id: string; via?: string; from: { address: string }; body: { text: string }; relation?: string };
type Page = { messages: Message[]; next: number };
type Published = { id: string; topic: string; seq: number; reached: number; queued: number; refused: number; refusals?: { address: string; code: string }[] };
type Topic = { topic: string; subscribers: number; subscribed: boolean; may_publish: boolean; behind?: number; access: string; publish: string };

const inbox = async (wire: BrokerWire) => (await wire.request<Page>("inbox")).messages;
const texts = async (wire: BrokerWire) => (await inbox(wire)).map((m) => m.body.text);
const publish = (wire: BrokerWire, topic: string, body: string, extra: Record<string, unknown> = {}) =>
  wire.request<Published>("publish", { topic, body, ...extra });

/** main is a root with lead la under it and worker wa under la; other is an unrelated root */
async function fleet(broker: BrokerFixture) {
  const main = await placed(broker, "main", 100);
  const la = await placed(broker, "la", 200, [100]);
  const wa = await placed(broker, "wa", 300, [200, 100]);
  const other = await placed(broker, "other", 900);
  return { main, la, wa, other };
}

brokerSuite("broker topics", (start) => {
  test("a connection without local_addresses reads a topic's endpoints as me/, and the topic as local/# everywhere", async () => {
    const broker = await start();
    const legacy = await broker.wire();
    await legacy.request("hello", { protocol: "scp/1", capabilities: [], claim: { handle: "old", harness: "codex" } });
    const fresh = await broker.agent("fresh");
    expect(await legacy.request("topic_create", { topic: "me/#mixed", open: "all" })).toMatchObject({ topic: "local/#mixed", owner: "me/old" });
    await fresh.request("subscribe", { topic: "local/#mixed" });
    expect((await fresh.request<{ topics: object[] }>("topics")).topics).toMatchObject([{ topic: "local/#mixed", owner: "local/old" }]);
    await fresh.request("publish", { topic: "local/#mixed", body: "hi" });
    const { messages } = await legacy.request<{ messages: object[] }>("inbox");
    expect(messages).toMatchObject([{ from: { address: "me/fresh" }, to: "local/#mixed", via: "local/#mixed" }]);
  });

  test("hello advertises topics and a send to a topic address is refused", async () => {
    const broker = await start();
    const a = await broker.agent("a");
    expect(a.hello.capabilities).toContain("topics");
    await a.request("topic_create", { topic: "local/#news" });
    expect(await refusal(a.request("send", { to: "local/#news", body: "x" }))).toBe("invalid_params");
    expect(await refusal(a.request("topic_create", { topic: "local/#news" }))).toBe("invalid_params");
    expect(await refusal(a.request("topic_create", { topic: "local/#Bad" }))).toBe("invalid_params");
    expect(await refusal(a.request("subscribe", { topic: "acme/#news" }))).toBe("not_found");
  });

  test("one publish reaches every subscriber but the publisher, with from the publisher and via the topic, and a reply goes to the publisher", async () => {
    const broker = await start();
    const { main, la, wa } = await fleet(broker);
    expect(await main.request("topic_create", { topic: "#news" })).toMatchObject({ topic: "local/#news", access: "private", subscribers: 1, subscribed: true });
    for (const wire of [la, wa]) expect(await wire.request("subscribe", { topic: "me/#news" })).toEqual({ topic: "local/#news", cursor: 0, replayed: 0 });
    const sent = await publish(la, "local/#news", "hello all");
    expect(sent).toMatchObject({ topic: "local/#news", seq: 1, reached: 2, queued: 0, refused: 0 });
    expect(sent).not.toHaveProperty("deliveries");
    expect(await texts(la)).toEqual([]);
    for (const wire of [main, wa]) {
      const [message] = await inbox(wire);
      expect(message).toMatchObject({ id: sent.id, via: "local/#news", from: { address: "local/la" }, to: "local/#news", body: { text: "hello all" } });
      expect(message).not.toHaveProperty("relation");
    }
    const [got] = await inbox(wa);
    await wa.request("send", { to: "la", kind: "reply", reply_to: got!.id, body: "thanks" });
    expect(await texts(la)).toEqual(["thanks"]);
    expect(await texts(main)).toEqual(["hello all"]);
    const watcher = await broker.observer();
    expect((await watcher.request<{ topics: Topic[] }>("topics")).topics).toMatchObject([{ topic: "local/#news", subscribers: 3 }]);
  });

  test("a new topic admits only its creator and the creator's descendants", async () => {
    const broker = await start();
    const { main, la, wa, other } = await fleet(broker);
    await la.request("topic_create", { topic: "local/#lane" });
    expect(await refusal(other.request("subscribe", { topic: "local/#lane" }))).toBe("not_found");
    expect(await refusal(publish(other, "local/#lane", "x"))).toBe("not_found");
    expect(await other.request("topics")).toEqual({ topics: [] });
    await wa.request("subscribe", { topic: "local/#lane" });
    expect((await main.request<{ topics: Topic[] }>("topics")).topics).toMatchObject([{ topic: "local/#lane", subscribed: false }]);
    expect(await refusal(main.request("subscribe", { topic: "local/#lane" }))).toBe("not_found");
    expect((await publish(wa, "local/#lane", "up")).reached).toBe(1);
  });

  test("an orchestrator adds and subscribes an agent below it, never one beside it", async () => {
    const broker = await start();
    const { main, la, wa, other } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#ops", subscribe: false });
    expect(await la.request("topic_add", { topic: "local/#ops", endpoint: "wa" })).toMatchObject({ subscribers: 1 });
    expect(await refusal(wa.request("topic_add", { topic: "local/#ops", endpoint: "la" }))).toBe("scope_refused");
    expect(await refusal(main.request("topic_add", { topic: "local/#ops", endpoint: "other" }))).toBe("scope_refused");
    expect((await publish(main, "local/#ops", "go")).reached).toBe(1);
    expect(await texts(wa)).toEqual(["go"]);
    const human = await broker.human();
    await human.request("topic_add", { topic: "local/#ops", endpoint: "other", subscribe: false });
    expect(await other.request("subscribe", { topic: "local/#ops" })).toMatchObject({ topic: "local/#ops" });
    expect(await la.request("topic_add", { topic: "local/#ops", endpoint: "wa", remove: true })).toMatchObject({ subscribers: 2 });
  });

  test("opening widens to the tree and every agent, create --open opens at once, and only a steward opens", async () => {
    const broker = await start();
    const { main, la, wa, other } = await fleet(broker);
    await la.request("topic_create", { topic: "local/#lane" });
    expect(await refusal(wa.request("topic_open", { topic: "local/#lane", to: "org" }))).toBe("scope_refused");
    expect(await la.request("topic_open", { topic: "local/#lane", to: "tree" })).toMatchObject({ access: "tree" });
    await main.request("subscribe", { topic: "local/#lane" });
    expect(await refusal(other.request("subscribe", { topic: "local/#lane" }))).toBe("not_found");
    expect(await main.request("topic_open", { topic: "local/#lane", to: "org" })).toMatchObject({ access: "org" });
    await other.request("subscribe", { topic: "local/#lane" });
    expect(await main.request("topic_open", { topic: "local/#lane", to: "private" })).toMatchObject({ access: "private", subscribers: 1 });
    expect(await refusal(publish(other, "local/#lane", "x"))).toBe("not_found");
    expect(await other.request("topic_create", { topic: "local/#all", open: true })).toMatchObject({ access: "all" });
    expect(await wa.request("subscribe", { topic: "local/#all" })).toMatchObject({ topic: "local/#all" });
    expect(await refusal(la.request("topic_rm", { topic: "local/#all" }))).toBe("scope_refused");
    expect(await other.request("topic_rm", { topic: "local/#all" })).toEqual({ removed: "local/#all" });
    expect(await refusal(wa.request("subscribe", { topic: "local/#all" }))).toBe("not_found");
  });

  test("a publish-restricted topic takes posts only from stewards and members added with publish", async () => {
    const broker = await start();
    const { main, la, wa } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#orders", publish: "restricted" });
    await la.request("subscribe", { topic: "local/#orders" });
    await wa.request("subscribe", { topic: "local/#orders" });
    expect((await wa.request<{ topics: Topic[] }>("topics")).topics[0]).toMatchObject({ publish: "restricted", may_publish: false });
    expect(await refusal(publish(wa, "local/#orders", "x"))).toBe("scope_refused");
    expect(await refusal(publish(la, "local/#orders", "x"))).toBe("scope_refused");
    expect((await publish(main, "local/#orders", "from the owner")).reached).toBe(2);
    expect(await refusal(la.request("topic_add", { topic: "local/#orders", endpoint: "wa", publish: true }))).toBe("scope_refused");
    await main.request("topic_add", { topic: "local/#orders", endpoint: "wa", publish: true });
    expect((await publish(wa, "local/#orders", "now allowed")).reached).toBe(2);
    await main.request("topic_open", { topic: "local/#orders", publish: "subscribers" });
    expect((await main.request<{ topics: Topic[] }>("topics", { topic: "local/#orders" })).topics[0]).toMatchObject({ publish: "subscribers" });
  });

  test("each subscription keeps its cursor, retention replays to late joiners and a muted subscriber catches up", async () => {
    const broker = await start();
    const { main, la, wa } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#log", retain: 2 });
    for (const n of [1, 2, 3]) await publish(main, "local/#log", `m${n}`);
    expect(await la.request("subscribe", { topic: "local/#log", replay: true })).toEqual({ topic: "local/#log", cursor: 3, replayed: 2 });
    expect(await texts(la)).toEqual(["m2", "m3"]);
    expect(await wa.request("subscribe", { topic: "local/#log", replay: 1 })).toEqual({ topic: "local/#log", cursor: 3, replayed: 1 });
    expect(await texts(wa)).toEqual(["m3"]);
    expect(await la.request("mute", { topic: "local/#log", muted: true })).toEqual({ topic: "local/#log", muted: true });
    expect((await publish(main, "local/#log", "m4")).reached).toBe(1);
    expect((await la.request<{ topics: Topic[] }>("topics")).topics[0]).toMatchObject({ behind: 1 });
    await la.request("mute", { topic: "local/#log", muted: false });
    expect(await la.request("subscribe", { topic: "local/#log", replay: true })).toEqual({ topic: "local/#log", cursor: 4, replayed: 1 });
    expect(await texts(la)).toEqual(["m2", "m3", "m4"]);
    expect(await la.request("unsubscribe", { topic: "local/#log" })).toEqual({ unsubscribed: true });
    expect((await publish(main, "local/#log", "m5")).reached).toBe(1);
    expect(await refusal(main.request("topic_open", { topic: "local/#log", retain: 101 }))).toBe("too_large");
  });

  test("subscriptions survive a broker restart and a rename", async () => {
    const broker = await start();
    const { main, other } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#keep", open: "org" });
    await other.request("subscribe", { topic: "local/#keep" });
    expect(await other.request("rename", { handle: "renamed" })).toMatchObject({ address: "local/renamed" });
    await broker.restart();
    const renamed = await placed(broker, "renamed", 900);
    expect(renamed.id).toBe(other.id);
    const root = await placed(broker, "main", 100);
    expect((await publish(root, "local/#keep", "still here")).reached).toBe(1);
    expect(await texts(renamed)).toEqual(["still here"]);
  });

  test("a scope refusal counts for that subscriber alone and is named only to a publisher that sees it", async () => {
    const broker = await start();
    const { main, la, wa } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#q" });
    await la.request("subscribe", { topic: "local/#q" });
    await wa.request("subscribe", { topic: "local/#q" });
    expect(await publish(wa, "local/#q", "x")).toMatchObject({ reached: 2, refused: 0 });
    await la.request("rules_set", { in: ["ep:main"] });
    const refused = await publish(wa, "local/#q", "y");
    expect(refused).toMatchObject({ reached: 1, refused: 1, refusals: [{ address: "local/la", code: "not_found" }] });
    expect(await texts(main)).toEqual(["x", "y"]);
    expect(await texts(la)).toEqual(["x"]);
  });

  test("a subscriber the publisher cannot see is counted but not named, and a policy refusal counts for its subscriber alone", async () => {
    const broker = await start({ policy: { rules: [{ match: "ep:main", send_to: ["ep:wa", "ep:other"] }] } });
    const { main, la, wa, other } = await fleet(broker);
    await la.request("topic_create", { topic: "local/#h", open: "org" });
    await other.request("subscribe", { topic: "local/#h" });
    await other.request("rules_set", { in: ["ep:main"] });
    const hidden = await publish(wa, "local/#h", "x");
    expect(hidden).toMatchObject({ reached: 1, refused: 1 });
    expect(hidden).not.toHaveProperty("refusals");
    await wa.request("subscribe", { topic: "local/#h" });
    const policed = await publish(main, "local/#h", "y");
    expect(policed).toMatchObject({ reached: 2, refused: 1, refusals: [{ address: "local/la", code: "policy_refused" }] });
    expect(await texts(wa)).toEqual(["y"]);
    expect(await texts(other)).toEqual(["y"]);
  });

  test("a subscriber the topic stops admitting loses its subscription", async () => {
    const broker = await start();
    const { main, other } = await fleet(broker);
    const human = await broker.human();
    await human.request("group", { action: "create", name: "qa" });
    await human.request("group", { action: "add", name: "qa", endpoint: "other" });
    await main.request("topic_create", { topic: "local/#g", open: "group:qa" });
    await other.request("subscribe", { topic: "local/#g" });
    await human.request("group", { action: "remove", name: "qa", endpoint: "other" });
    expect(await publish(main, "local/#g", "x")).toMatchObject({ reached: 0, refused: 0 });
    expect((await main.request<{ topics: Topic[] }>("topics")).topics[0]).toMatchObject({ subscribers: 1 });
    expect(await refusal(other.request("subscribe", { topic: "local/#g" }))).toBe("not_found");
  });

  test("a watcher that sees the endpoints but not the topic gets the message event without via", async () => {
    const broker = await start();
    const { la, wa } = await fleet(broker);
    const lb = await placed(broker, "lb", 400, [100]);
    await la.request("topic_create", { topic: "local/#private" });
    for (const wire of [lb, la]) await wire.request("watch");
    await publish(wa, "local/#private", "x");
    await waitFor(() => lb.fleet("message").length === 1 && la.fleet("message").length === 1, "message events");
    expect(lb.fleet("message")[0]).not.toHaveProperty("via");
    expect(la.fleet("message")[0]).toMatchObject({ via: "local/#private" });
    const rows = await lb.request<{ rows: { event: string }[] }>("log", { limit: 50 });
    expect(rows.rows.some((r) => r.event === "publish" || r.event === "topic_create")).toBe(false);
  });

  test("a published message is never a parent directive", async () => {
    const broker = await start();
    const claim = { process: key(process.pid), session: "main-session", lineage: [key(process.pid)] };
    const main = await broker.agent("main", "claude-code", {}, claim);
    const grant = await main.request<{ token: string }>("grant", { name: "w1", spawn: true });
    const worker = await broker.agent("w1", "codex", {}, { grant: grant.token, process: key(999991), session: "worker-session" });
    const hook = await broker.hook({ handle: "w1", harness: "codex", process: key(999991), session: "worker-session" });
    await main.request("topic_create", { topic: "local/#d" });
    await worker.request("subscribe", { topic: "local/#d" });
    await publish(main, "local/#d", "broadcast");
    expect(await hook.request("inject", { stop: true, directives: true })).not.toHaveProperty("directives");
    await main.request("send", { to: "w1", body: "steer" });
    expect(await hook.request("inject", { stop: true, directives: true })).toMatchObject({ directives: [{ body: { text: "steer" } }] });
  });

  test("replay skips policy-refused messages, recovers a retained hole by count and wakes a waiting reader", async () => {
    const broker = await start({ policy: { rules: [{ match: "ep:la", send_to: ["ep:main"] }] } });
    const { main, la, wa } = await fleet(broker);
    const lb = await placed(broker, "lb", 400, [100]);
    await main.request("topic_create", { topic: "local/#rr", retain: 5 });
    await publish(la, "local/#rr", "from la");
    await publish(main, "local/#rr", "from main");
    expect(await wa.request("subscribe", { topic: "local/#rr", replay: true })).toMatchObject({ replayed: 1 });
    expect(await texts(wa)).toEqual(["from main"]);
    await wa.request("rules_set", { in: ["ep:main"] });
    expect(await publish(lb, "local/#rr", "missed")).toMatchObject({ refused: 1 });
    expect(await publish(main, "local/#rr", "after")).toMatchObject({ reached: 1 });
    await wa.request("rules_set", { scope: "open" });
    const waiting = wa.request<Page>("inbox", { after: (await wa.request<Page>("inbox")).next, wait_s: 10 });
    const began = Date.now();
    expect(await wa.request("subscribe", { topic: "local/#rr", replay: 2 })).toMatchObject({ replayed: 1 });
    expect((await waiting).messages.map((m) => m.body.text)).toEqual(["missed"]);
    expect(Date.now() - began).toBeLessThan(5000);
  });

  test("a group admin is no steward of a member's topics, and a tree admin is", async () => {
    const broker = await start();
    const { main, la, other } = await fleet(broker);
    const human = await broker.human();
    await human.request("group", { action: "create", name: "ops" });
    await human.request("group", { action: "add", name: "ops", endpoint: "la" });
    await human.request("admin", { action: "grant", subject: "other", group: "ops" });
    await la.request("topic_create", { topic: "local/#mine" });
    expect(await refusal(other.request("topic_rm", { topic: "local/#mine" }))).toBe("not_found");
    await human.request("admin", { action: "grant", subject: "other", tree: "main" });
    expect(await other.request("topic_open", { topic: "local/#mine", to: "tree" })).toMatchObject({ access: "tree" });
    expect((await main.request<{ topics: Topic[] }>("topics")).topics[0]).toMatchObject({ topic: "local/#mine" });
  });

  test("a human without a terminal publishes without the human's scope exemption", async () => {
    const broker = await start();
    const { main, la } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#hq", subscribe: false });
    await la.request("subscribe", { topic: "local/#hq" });
    await la.request("rules_set", { in: ["ep:main"] });
    expect(await publish(await broker.human(), "local/#hq", "verified")).toMatchObject({ reached: 1, refused: 0 });
    const unverified = await publish(await broker.human(false), "local/#hq", "unverified");
    expect(unverified).toMatchObject({ reached: 0, refused: 1 });
    expect(unverified).not.toHaveProperty("refusals");
    expect(await texts(la)).toEqual(["verified"]);
  });

  test("a narrow-only shell does not grant publish", async () => {
    const broker = await start();
    const { main } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#n", publish: "restricted" });
    const shell = await broker.wire();
    await shell.hello({ human: true, tty: true, lineage: [key(101), key(100)] });
    expect(await refusal(shell.request("topic_add", { topic: "local/#n", endpoint: "wa", publish: true }))).toBe("scope_refused");
    expect(await shell.request("topic_add", { topic: "local/#n", endpoint: "wa" })).toMatchObject({ topic: "local/#n" });
    expect(await main.request("topic_add", { topic: "local/#n", endpoint: "wa", publish: true })).toMatchObject({ topic: "local/#n" });
  });

  test("a narrow-only shell does not turn a group topic into a tree topic", async () => {
    const broker = await start();
    const { main } = await fleet(broker);
    const human = await broker.human();
    await human.request("group", { action: "create", name: "qa" });
    await human.request("group", { action: "add", name: "qa", endpoint: "la" });
    await main.request("topic_create", { topic: "local/#n", open: "group:qa" });
    const shell = await broker.wire();
    await shell.hello({ human: true, tty: true, lineage: [key(101), key(100)] });
    expect(await refusal(shell.request("topic_open", { topic: "local/#n", to: "tree" }))).toBe("scope_refused");
    expect(await shell.request("topic_open", { topic: "local/#n", to: "private" })).toMatchObject({ access: "private" });
    expect(await main.request("topic_open", { topic: "local/#n", to: "tree" })).toMatchObject({ access: "tree" });
  });

  test("a tree topic follows its owner's tree after a re-home", async () => {
    const broker = await start();
    const { main, la, wa } = await fleet(broker);
    await la.request("topic_create", { topic: "local/#t", open: "tree" });
    await main.request("subscribe", { topic: "local/#t" });
    await wa.request("subscribe", { topic: "local/#t" });
    expect(await publish(la, "local/#t", "before")).toMatchObject({ reached: 2 });
    const human = await broker.human();
    await human.request("unlink", { endpoint: "la" });
    expect(await publish(la, "local/#t", "after")).toMatchObject({ reached: 1 });
    expect(await refusal(main.request("subscribe", { topic: "local/#t" }))).toBe("not_found");
    expect(await texts(main)).toEqual(["before"]);
  });

  test("publishing back and forth pauses the pair as sends do", async () => {
    const broker = await start({ limits: { pingPongAlternations: 2 } });
    const { main, la } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#pp" });
    await la.request("subscribe", { topic: "local/#pp" });
    expect(await publish(main, "local/#pp", "1")).toMatchObject({ reached: 1 });
    expect(await publish(la, "local/#pp", "2")).toMatchObject({ reached: 1 });
    expect(await publish(main, "local/#pp", "3")).toMatchObject({ reached: 1 });
    expect(await publish(la, "local/#pp", "4")).toMatchObject({ reached: 0, refused: 1, refusals: [{ address: "local/main", code: "loop_guard" }] });
  });

  test("replay is refused while the policy fails to load", async () => {
    const broker = await start({ policy: { rules: [] } });
    const { main, wa } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#pol", retain: 2 });
    await publish(main, "local/#pol", "kept");
    broker.target.writePolicy("{ not json");
    expect(await refusal(wa.request("subscribe", { topic: "local/#pol", replay: true }))).toBe("policy_refused");
    expect(await texts(wa)).toEqual([]);
    broker.target.writePolicy({ rules: [] });
    expect(await wa.request("subscribe", { topic: "local/#pol", replay: true })).toMatchObject({ replayed: 1 });
  });

  test("a refusal that names a private topic is not shown to a watcher who cannot see the topic", async () => {
    const broker = await start();
    const { la, wa } = await fleet(broker);
    const lb = await placed(broker, "lb", 400, [100]);
    await la.request("topic_create", { topic: "local/#secret", publish: "restricted" });
    expect(await refusal(publish(wa, "local/#secret", "x"))).toBe("scope_refused");
    expect(JSON.stringify(await lb.request("log", { limit: 100 }))).not.toContain("#secret");
    expect(JSON.stringify(await la.request("log", { limit: 100 }))).toContain("#secret");
  });

  test("text like #123 hides no audit row from a scoped viewer, while every row about a private topic stays hidden", async () => {
    const broker = await start({ limits: { topicPerMinute: 1, threadMax: 1 } });
    const { main, la, wa } = await fleet(broker);
    const lb = await placed(broker, "lb", 400, [100]);
    await la.request("title", { text: "fix #123, paint it #fff, see repo/#45" });
    await la.request("topic_create", { topic: "#hush", subscribe: false });
    expect(await refusal(wa.request("topic_open", { topic: "#hush", to: "org" }))).toBe("scope_refused");
    await publish(la, "#hush", "one", { thread: "thr_hush" });
    expect(await refusal(publish(la, "#hush", "two", { thread: "thr_hush" }))).toBe("loop_guard");
    expect(await refusal(publish(la, "#hush", "three"))).toBe("rate_limited");
    expect(await refusal((await broker.human(false)).request("topic_open", { topic: "#hush", to: "org" }))).toBe("scope_refused");
    for (const viewer of [main, lb]) {
      const { rows } = await viewer.request<{ rows: { event: string; detail: { title?: string } }[] }>("log", { limit: 200 });
      expect(rows.find((r) => r.event === "title")?.detail.title).toBe("fix #123, paint it #fff, see repo/#45");
      expect(JSON.stringify(rows).includes("#hush")).toBe(viewer === main);
    }
  });

  test("replayed messages count toward the pair limits as they are delivered", async () => {
    const broker = await start({ limits: { pairPerMinute: 1 } });
    const { main, wa } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#pl", retain: 2 });
    await publish(main, "local/#pl", "one");
    await publish(main, "local/#pl", "two");
    expect(await wa.request("subscribe", { topic: "local/#pl", replay: true })).toMatchObject({ replayed: 1 });
    expect(await texts(wa)).toEqual(["one"]);
  });

  test("a muted subscriber the topic stops admitting loses its subscription at once", async () => {
    const broker = await start();
    const { main, other } = await fleet(broker);
    const human = await broker.human();
    await human.request("group", { action: "create", name: "qa" });
    await human.request("group", { action: "add", name: "qa", endpoint: "other" });
    await main.request("topic_create", { topic: "local/#m", open: "group:qa" });
    await other.request("subscribe", { topic: "local/#m" });
    await other.request("mute", { topic: "local/#m", muted: true });
    await human.request("group", { action: "remove", name: "qa", endpoint: "other" });
    await human.request("group", { action: "add", name: "qa", endpoint: "other" });
    expect((await other.request<{ topics: Topic[] }>("topics")).topics[0]).toMatchObject({ subscribed: false, subscribers: 1 });
  });

  test("a limited subscriber is refused alone while the others get the message, and idempotency repeats the result", async () => {
    const broker = await start({ limits: { pairPerMinute: 1 } });
    const { main, la, wa } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#s" });
    await la.request("subscribe", { topic: "local/#s" });
    await wa.request("subscribe", { topic: "local/#s" });
    await main.request("send", { to: "la", body: "direct" });
    const sent = await publish(main, "local/#s", "fan", { client_id: "c1" });
    expect(sent).toMatchObject({ reached: 1, refused: 1, refusals: [{ address: "local/la", code: "rate_limited" }] });
    expect(await texts(wa)).toEqual(["fan"]);
    expect(await publish(main, "local/#s", "fan", { client_id: "c1" })).toMatchObject({ id: sent.id, duplicate: true });
    expect(await refusal(publish(main, "local/#s", "other", { client_id: "c1" }))).toBe("invalid_params");
    expect(await texts(wa)).toEqual(["fan"]);
  });

  test("caps on subscribers, topics and retention refuse loudly", async () => {
    const broker = await start({ limits: { topicSubscribers: 2, topicsMax: 1, topicRetainMax: 3 } });
    const { main, la, wa } = await fleet(broker);
    expect(await refusal(main.request("topic_create", { topic: "local/#c", retain: 4 }))).toBe("too_large");
    await main.request("topic_create", { topic: "local/#c", retain: 3 });
    expect(await refusal(main.request("topic_create", { topic: "local/#d" }))).toBe("too_large");
    await la.request("subscribe", { topic: "local/#c" });
    expect(await refusal(wa.request("subscribe", { topic: "local/#c" }))).toBe("too_large");
    expect(await refusal(main.request("topic_add", { topic: "local/#c", endpoint: "wa" }))).toBe("too_large");
    expect(main.hello.limits).toMatchObject({ topicSubscribers: 2, topicsMax: 1, topicRetainMax: 3 });
  });

  test("a publish refuses reply, require_reply and live, and a topic rate per minute applies", async () => {
    const broker = await start({ limits: { topicPerMinute: 1 } });
    const { main } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#r" });
    for (const extra of [{ kind: "reply" }, { kind: "request", require_reply: true }, { live: true }, { to: "la" }])
      expect(await refusal(main.request("publish", { topic: "local/#r", body: "x", ...extra }, { unchecked: true }))).toBe("invalid_params");
    await publish(main, "local/#r", "one");
    expect(await refusal(publish(main, "local/#r", "two"))).toBe("rate_limited");
  });
});

brokerSuite("broker topic judge", (start) => {
  test("a retained message is not replayed across a judge boundary its publish did not cross", async () => {
    const judge = { mode: "enforce", model: { id: "openai/test-judge", key_env: "CONFORMANCE_MISSING_JUDGE_KEY" }, boundaries: [{ to: "ep:wa" }] };
    const broker = await start({ policy: { rules: [], judge } });
    const { main, la, wa } = await fleet(broker);
    await main.request("topic_create", { topic: "local/#j", retain: 2 });
    await publish(main, "local/#j", "plain");
    expect(await la.request("subscribe", { topic: "local/#j", replay: true })).toMatchObject({ replayed: 1 });
    expect(await wa.request("subscribe", { topic: "local/#j", replay: true })).toMatchObject({ replayed: 0 });
    expect(await publish(main, "local/#j", "judged now")).toMatchObject({ reached: 2 });
    expect(await texts(wa)).toEqual(["judged now"]);
  });
});

brokerSuite(
  "broker topic wakes",
  (start) => {
    test("a hibernated subscriber is queued and woken like any recipient", async () => {
      const broker = await start({
        files: { "config/scp/wakers.json": JSON.stringify({ vm: { command: ["sh", "-c", 'cat > "$HOME/wake.json"'], timeout_s: 2 } }) },
      });
      const { main, la } = await fleet(broker);
      await main.request("topic_create", { topic: "local/#wake" });
      await la.request("subscribe", { topic: "local/#wake" });
      await la.request("hibernate", { wake: "vm", ref: "box" });
      await la.close();
      const sent = await publish(main, "local/#wake", "wake up");
      expect(sent).toMatchObject({ reached: 0, queued: 1, refused: 0 });
      const path = join(broker.target.home, "wake.json");
      await waitFor(() => existsSync(path) && readFileSync(path, "utf8").length > 0, "subscriber woken", 3000);
      expect(JSON.parse(readFileSync(path, "utf8"))).toMatchObject({ endpoint: "local/la", message: { id: sent.id } });
    });
  },
  { referenceWakers: true },
);
