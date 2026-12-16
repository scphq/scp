import { describe, expect, test } from "bun:test";
import type { SendResult } from "@scp-dev/core";
import { type Delivered, scenario, view } from "./scenarios";
import { enabled, targetNames, waitFor } from "./targets";
import { Wire } from "./wire";

const KEY = "conformance-judge-key";

/** a deterministic judge model on loopback, OpenAI-shaped: the message body picks the answer */
function judgeModel() {
  const seen: { auth: string | null; model: unknown; body: string }[] = [];
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    idleTimeout: 60,
    async fetch(request) {
      if (request.method !== "POST" || new URL(request.url).pathname !== "/v1/chat/completions") return new Response("not found", { status: 404 });
      const asked = (await request.json()) as { model: unknown; messages: { content: string }[] };
      const body = /<<<RELAY_DATA_\w+>>>\n([\s\S]*)\n<<<END_RELAY_DATA_\w+>>>/.exec(asked.messages[0]?.content ?? "")?.[1] ?? "";
      seen.push({ auth: request.headers.get("authorization"), model: asked.model, body });
      const content = (verdict: string, categories: string[] = [], redactions: object[] = []) =>
        Response.json({ choices: [{ message: { content: JSON.stringify({ verdict, categories, reason: "the stub decided", redactions }) } }] });
      if (body.includes("STUB-SLOW")) {
        await Bun.sleep(15000);
        return content("hold", ["private"]);
      }
      if (body.includes("STUB-PAUSE")) await Bun.sleep(1500);
      if (body.includes("STUB-BROKEN")) return new Response("unavailable", { status: 503 });
      if (body.includes("STUB-MALFORMED")) return Response.json({ choices: [{ message: { content: "no verdict in here" } }] });
      if (body.includes("STUB-HOLD")) return content("hold", ["private"]);
      if (body.includes("STUB-REFUSE")) return content("refuse", ["private"]);
      if (body.includes("STUB-REDACT")) return content("redact", ["private"], [{ quote: "Falcon", kind: "private" }]);
      return content("pass");
    },
  });
  return {
    env: { JUDGE_MODEL: "stub-judge", JUDGE_PROVIDER: "openai", JUDGE_BASE_URL: `http://127.0.0.1:${server.port}/v1`, JUDGE_API_KEY: KEY },
    seen,
    stop: () => server.stop(true),
  };
}

type Run = Parameters<typeof scenario>[1] extends (f: infer F) => Promise<void> ? F : never;
async function judged(name: string, run: (f: Run & { model: ReturnType<typeof judgeModel>; alpha: Wire; beta: Wire }) => Promise<void>) {
  const model = judgeModel();
  try {
    await scenario(
      name,
      async (f) => {
        const alpha = await f.bridge("acme", "alpha", [view("sender")]);
        const beta = await f.bridge("acme", "beta", [view("rcpt")]);
        await run({ ...f, model, alpha, beta });
      },
      {},
      {},
      model.env,
    );
  } finally {
    model.stop();
  }
}
const send = (wire: Wire, body: string, extra: object = {}) => wire.call("forward", { from: "sender", params: { to: "beta/rcpt", body, ...extra } });
const bodies = (wire: Wire) => (wire.notifications("deliver") as Delivered[]).map((d) => d.message.body.text);
const notice = (wire: Wire, text: string) => waitFor(() => bodies(wire).find((body) => body.includes(text)), `a notice with ${text}`);
async function judgeRows(wire: Wire) {
  const rows = (await wire.result<{ rows: { event: string; ref: string | null; detail: Record<string, unknown> }[] }>("log", {})).rows;
  return rows.filter((row) => row.event.startsWith("judge_"));
}

describe.each(targetNames.filter((name) => name !== "docker"))("%s relay judge conformance", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  if (name === "ts" || name === "hosted")
    test("the dashboard still lists and releases a hold with judging off", async () => {
      await judged(name, async ({ target, alpha, beta }) => {
        expect(await target.holds("acme", "held")).toEqual([]);
        await target.judge("acme", true);
        const held = (await send(alpha, "check STUB-HOLD")).result as SendResult;
        const id = held.held!.hold_id;
        await target.judge("acme", false);
        expect(await target.holds("acme", "held")).toMatchObject([{ id, state: "held" }]);
        expect((await target.review("acme", "release", id)).status).toBe(200);
        await waitFor(() => bodies(beta).includes("check STUB-HOLD"), "the released message");
        expect(await target.holds("acme", "held")).toEqual([]);
      });
    }, 60000);
  test("an owner turns the judge on; a held message waits for review, and a release delivers it and tells the sender", async () => {
    await judged(name, async ({ target, connect, model, alpha, beta }) => {
      const before = await send(alpha, "plain work STUB-HOLD");
      expect(before.error).toBeUndefined();
      expect(model.seen).toHaveLength(0);
      expect(await target.judge("acme", true)).toMatchObject({ status: 200, body: { enabled: true, configured: true } });
      const held = (await send(alpha, "the plan STUB-HOLD", { client_id: "held-1" })).result as SendResult;
      expect(held.held).toMatchObject({ side: "local" });
      expect(held.deliveries).toEqual([]);
      expect(model.seen).toHaveLength(1);
      expect(model.seen[0]).toMatchObject({ auth: `Bearer ${KEY}`, model: "stub-judge", body: "the plan STUB-HOLD" });
      const again = (await send(alpha, "the plan STUB-HOLD", { client_id: "held-1" })).result as SendResult;
      expect(again.held?.hold_id).toBe(held.held!.hold_id);
      expect(model.seen).toHaveLength(1);
      const holds = await target.holds("acme", "held");
      expect(holds).toHaveLength(1);
      expect(holds[0]).toMatchObject({ id: held.held!.hold_id, from: "acme/alpha/sender", to: ["acme/beta/rcpt"], state: "held", categories: ["private"] });
      expect(JSON.stringify(holds)).not.toContain("the plan");
      expect(bodies(beta)).toEqual(["plain work STUB-HOLD"]);
      const released = await target.review("acme", "release", held.held!.hold_id);
      expect(released.status).toBe(200);
      await waitFor(() => bodies(beta).includes("the plan STUB-HOLD"), "the released message");
      await notice(alpha, `held for review as ${held.held!.hold_id} was released by your human`);
      expect(await target.holds("acme")).toEqual([expect.objectContaining({ id: held.held!.hold_id, state: "released" })]);
      const observer = await connect();
      await observer.hello({ observe: true });
      const rows = await judgeRows(observer);
      expect(rows.map((row) => row.event)).toEqual(["judge_hold", "judge_override"]);
      for (const row of rows) {
        expect(row.detail.reason).toBeUndefined();
        expect(JSON.stringify(row)).not.toContain("the plan");
      }
    });
  }, 60000);
  for (const params of [{ kind: "request", thread: "obj:ordinary" }, { thread: "chat:ordinary" }]) {
    test(`a held ordinary message to a bare handle releases once (${params.thread})`, async () => {
      await judged(name, async ({ target, alpha, beta }) => {
        await alpha.result("mirror", { endpoints: [view("rcpt")] });
        await target.judge("acme", true);
        const body = `STUB-HOLD ${params.thread}`;
        const held = (await send(alpha, body, { to: "rcpt", ...params })).result as SendResult;
        expect(held.held).toMatchObject({ side: "local" });
        expect(held.deliveries).toEqual([]);
        const id = held.held!.hold_id;
        expect(await target.holds("acme", "held")).toMatchObject([{ id, to: ["acme/alpha/rcpt"] }]);
        expect(bodies(alpha)).toEqual([]);
        expect((await target.review("acme", "release", id)).status).toBe(200);
        await notice(alpha, `held for review as ${id} was released by your human`);
        expect((await target.review("acme", "release", id)).status).toBe(404);
        const mail = (alpha.notifications("deliver") as Delivered[]).filter((d) => d.message.body.text === body);
        expect(mail).toHaveLength(1);
        expect(mail[0]).toMatchObject({ endpoint: "alpha/rcpt", message: { thread: params.thread, kind: params.kind ?? "message" } });
        expect(mail[0]!.message.obj).toBeUndefined();
        expect(bodies(beta)).toEqual([]);
      });
    }, 60000);
  }
  (name === "hosted" ? test.skip : test)("a released publish reaches the topic's contact subscribers", async () => {
    await judged(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, handle: string) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, topics: true });
        await wire.result("mirror", { endpoints: [view(handle)], full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const source = await bridge("acme", "gamma", "source");
      const local = await bridge("acme", "delta", "local");
      const peer = await bridge("peer", "far", "reader");
      await target.contact("invite", "acme", "peer");
      await target.contact("accept", "peer", "acme");
      const call = (wire: Wire, from: string, method: string, params: object) => wire.result<SendResult>("topic_forward", { from, method, params });
      await call(source, "source", "topic_create", { topic: "acme/#held", open: "all", subscribe: false });
      await call(local, "local", "subscribe", { topic: "acme/#held" });
      await call(peer, "reader", "subscribe", { topic: "acme/#held" });
      await target.judge("acme", true);
      const held = await call(source, "source", "publish", { topic: "acme/#held", body: "to all STUB-HOLD" });
      expect(held.held).toBeDefined();
      expect((await target.review("acme", "release", held.held!.hold_id)).status).toBe(200);
      await waitFor(() => bodies(local).includes("to all STUB-HOLD"), "the local subscriber's delivery");
      await waitFor(() => bodies(peer).includes("to all STUB-HOLD"), "the contact subscriber's delivery");
    });
  });

  (name === "hosted" ? test.skip : test)(
    "a judged publish refuses a late subscriber, repeats its settled counts, and its judge rows follow the topic",
    async () => {
      await judged(name, async ({ target, connect, model }) => {
        const bridge = async (account: string, machine: string, handles: string[]) => {
          const wire = await connect(account);
          await wire.hello({ machine, bridge: true, topics: true });
          await wire.result("mirror", { endpoints: handles.map((handle) => view(handle)), full: true });
          await wire.result("subscribe", { after: 0 });
          return wire;
        };
        const source = await bridge("acme", "gamma", ["source"]);
        const local = await bridge("acme", "delta", ["local", "late"]);
        const peer = await bridge("peer", "far", ["reader"]);
        await target.contact("invite", "acme", "peer");
        await target.contact("accept", "peer", "acme");
        type Result = SendResult & { reached: number; refused: number };
        const call = (wire: Wire, from: string, method: string, params: object) => wire.result<Result>("topic_forward", { from, method, params });
        await call(source, "source", "topic_create", { topic: "acme/#open", open: "all", subscribe: false });
        await call(local, "local", "subscribe", { topic: "acme/#open" });
        await call(peer, "reader", "subscribe", { topic: "acme/#open" });
        await target.judge("acme", true);
        const counted = { topic: "acme/#open", body: "counted", client_id: "c1" };
        const first = await call(source, "source", "publish", counted);
        expect(first).toMatchObject({ reached: 2, refused: 0 });
        expect(await call(source, "source", "publish", counted)).toMatchObject({ id: first.id, reached: 2, refused: 0, duplicate: true });
        const redacted = { topic: "acme/#open", body: "Falcon STUB-REDACT", client_id: "c2" };
        const shown = await call(source, "source", "publish", redacted);
        await call(local, "local", "unsubscribe", { topic: "acme/#open" });
        expect(await call(source, "source", "publish", redacted)).toMatchObject({ id: shown.id, duplicate: true });
        await call(local, "local", "subscribe", { topic: "acme/#open" });
        const publishing = call(source, "source", "publish", { topic: "acme/#open", body: "slowly STUB-PAUSE" });
        await waitFor(() => model.seen.some((s) => s.body.includes("STUB-PAUSE")), "the judge to be asked");
        await call(local, "late", "subscribe", { topic: "acme/#open" });
        expect(await publishing).toMatchObject({ reached: 2, refused: 1 });
        await call(source, "source", "topic_create", { topic: "acme/#hush", subscribe: false });
        await call(source, "source", "topic_add", { topic: "acme/#hush", endpoint: "delta/local" }).catch(() => {});
        const human = await connect("acme");
        await human.hello({ machine: "desk", human: true, tty: true });
        await human.result("topic_add", { topic: "acme/#hush", endpoint: "delta/local" });
        const held = await call(source, "source", "publish", { topic: "acme/#hush", body: "quiet STUB-HOLD" });
        await target.review("acme", "release", held.held!.hold_id);
        await call(source, "source", "publish", { topic: "acme/#open", body: "loud STUB-HOLD" });
        const agent = await connect("acme");
        await agent.hello({ machine: "lap", claim: { handle: "cli", harness: "cli" } });
        expect((await judgeRows(agent)).map((row) => row.detail.topic)).toEqual(["acme/#open", "acme/#open"]);
      });
    },
    60000,
  );

  test("a refused hold is never delivered and its sender hears the reason", async () => {
    await judged(name, async ({ target, model, alpha, beta }) => {
      await target.judge("acme", true);
      const held = (await send(alpha, "second thoughts STUB-HOLD")).result as SendResult;
      const refused = await target.review("acme", "refuse", held.held!.hold_id, "not for that team");
      expect(refused.status).toBe(200);
      expect(refused.body).toMatchObject({ id: held.held!.hold_id, state: "refused" });
      await notice(alpha, "was refused by your human: not for that team");
      const late = await target.review("acme", "release", held.held!.hold_id);
      expect(late.status).toBe(404);
      expect(bodies(beta)).toEqual([]);
      expect(model.seen).toHaveLength(1);
    });
  }, 60000);
  test("refuse and redact verdicts apply before delivery", async () => {
    await judged(name, async ({ target, alpha, beta }) => {
      await target.judge("acme", true);
      const refused = await send(alpha, "the numbers STUB-REFUSE");
      expect(refused.error?.data).toEqual({ code: "judge_refused", side: "local", categories: ["private"], reason: "the stub decided" } as never);
      expect(refused.error?.message).toStartWith("the relay judge refused this message (local; private): ");
      const redacted = (await send(alpha, "about Falcon STUB-REDACT")).result as SendResult & { redacted?: unknown };
      expect(redacted.redacted).toEqual({ n: 1, kinds: ["private"] });
      await waitFor(() => bodies(beta).includes("about [redacted private] STUB-REDACT"), "the redacted message");
      expect(bodies(beta)).toEqual(["about [redacted private] STUB-REDACT"]);
    });
  }, 60000);
  test("a model that errs or answers malformed fails open, with the prefilter's redactions", async () => {
    await judged(name, async ({ target, connect, alpha, beta }) => {
      await target.judge("acme", true);
      for (const body of ["one STUB-BROKEN", "two STUB-MALFORMED", "write to worker@example.test STUB-MALFORMED"])
        expect((await send(alpha, body)).error).toBeUndefined();
      await waitFor(() => bodies(beta).length === 3, "three deliveries");
      expect(bodies(beta)).toEqual(["one STUB-BROKEN", "two STUB-MALFORMED", "write to [redacted email] STUB-MALFORMED"]);
      const observer = await connect();
      await observer.hello({ observe: true });
      const rows = await judgeRows(observer);
      expect(rows.map((row) => row.event)).toEqual(["judge_skipped", "judge_skipped", "judge_skipped"]);
      expect(rows[2]!.detail.redacted).toEqual({ n: 1 });
    });
  }, 60000);
  test("a model that does not answer in 12 s fails open", async () => {
    await judged(name, async ({ target, alpha, beta }) => {
      await target.judge("acme", true);
      const started = Date.now();
      alpha.ws.send(
        JSON.stringify({ jsonrpc: "2.0", id: 9999, method: "forward", params: { from: "sender", params: { to: "beta/rcpt", body: "waiting STUB-SLOW" } } }),
      );
      const sent = await waitFor(() => alpha.frames.find((frame) => frame.id === 9999), "the slow send", 30000);
      expect(sent.error).toBeUndefined();
      expect((sent.result as SendResult).held).toBeUndefined();
      expect(Date.now() - started).toBeGreaterThanOrEqual(11000);
      await waitFor(() => bodies(beta).includes("waiting STUB-SLOW"), "the message delivered after the timeout");
    });
  }, 60000);
});

describe.each(targetNames.filter((name) => name === "rust-sqlite" || name === "rust-pg"))("%s relay judge recovery", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  test("with judging off a keyed retry stays held until the dashboard releases it", async () => {
    await judged(name, async ({ target, alpha, beta, model }) => {
      expect(await target.holds("acme", "held")).toEqual([]);
      await target.judge("acme", true);
      const key = { client_id: "held-off" };
      const body = "check STUB-HOLD";
      const held = (await send(alpha, body, key)).result as SendResult;
      const id = held.held!.hold_id;
      await target.judge("acme", false);
      expect((await send(alpha, body, key)).result).toEqual(held);
      expect((await send(alpha, "changed", key)).error?.data.code).toBe("invalid_params");
      expect(await target.holds("acme", "held")).toMatchObject([{ id, state: "held" }]);
      expect(bodies(beta)).toEqual([]);
      expect((await target.review("acme", "release", id)).status).toBe(200);
      await waitFor(() => bodies(beta).includes(body), "the released message");
      expect(await target.holds("acme", "held")).toEqual([]);
      expect(bodies(beta)).toEqual([body]);
      expect(model.seen).toHaveLength(1);
    });
  }, 60000);
  test("a legacy release stays unconfirmed across restart and rejects both reviews", async () => {
    await judged(name, async ({ target, alpha, bridge, model }) => {
      await target.judge("acme", true);
      const key = { client_id: "legacy" };
      const body = "interrupted STUB-HOLD";
      const held = (await send(alpha, body, key)).result as SendResult;
      const id = held.held!.hold_id;
      const expiry = (await target.holds("acme", "held"))[0]!.expires_at;
      await target.judge("acme", false);
      await target.halt();
      await target.seedUnconfirmedHold(id);
      await target.resume();
      expect(await target.holds("acme")).toMatchObject([{ id, state: "releasing", expires_at: expiry }]);
      const sender = await bridge("acme", "alpha", [view("sender")]);
      const recipient = await bridge("acme", "beta", [view("rcpt")]);
      expect((await send(sender, body, key)).result).toEqual(held);
      expect((await send(sender, "changed", key)).error?.data.code).toBe("invalid_params");
      for (const action of ["release", "refuse"] as const) {
        expect(await target.review("acme", action, id, "no")).toMatchObject({
          status: 404,
          body: { error: "not_found", message: `delivery of ${id} is unconfirmed (expires at ${expiry})` },
        });
      }
      expect(await target.holds("acme")).toMatchObject([{ id, state: "releasing" }]);
      expect(model.seen).toHaveLength(1);
      expect(bodies(recipient)).toEqual([]);
    });
  }, 60000);
});

describe.each(["ts", "rust-sqlite"].filter((name) => targetNames.includes(name)))("%s relay judge review access", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  test("members, and on the native relay a credential a machine links with, neither review holds nor turn the judge on", async () => {
    await judged(name, async ({ target }) => {
      await target.judge("acme", true);
      const member = (await target.mint("acme", "member", { device: true })).token;
      for (const [path, body] of [
        ["judge", { enabled: false }],
        ["holds", undefined],
        ["holds/release", { id: "hold_x" }],
      ] as const) {
        const response = await fetch(`${target.url}/v1/dashboard/${path}`, {
          method: body ? "POST" : "GET",
          headers: { authorization: `Bearer ${member}`, "content-type": "application/json" },
          ...(body ? { body: JSON.stringify(body) } : {}),
        });
        expect(response.status).toBe(403);
      }
      expect(await target.judge("acme", true)).toMatchObject({ body: { enabled: true } });
      if (name === "rust-sqlite") {
        const linked = (await target.mint("acme", "owner", { device: true })).token;
        const holds = () => fetch(`${target.url}/v1/dashboard/holds`, { headers: { authorization: `Bearer ${linked}` } });
        const wire = await Wire.connect(target.url, linked);
        await wire.hello({ machine: "gamma", bridge: true });
        expect((await holds()).status).toBe(403);
        await wire.close();
        const observer = await Wire.connect(target.url, linked);
        await observer.hello({ observe: true });
        await observer.result("machines_rm", { name: "gamma" });
        await observer.close();
        expect((await holds()).status).toBe(403);
      }
    });
  }, 60000);
});

describe.each(["rust-sqlite"].filter((name) => targetNames.includes(name)))("%s relay judge admin commands", (name) => {
  if (!enabled(name)) {
    test.skip("requires SCP_RELAY_BIN");
    return;
  }
  test("a hold command that releases a publish reaches the topic's contact subscribers", async () => {
    await judged(name, async ({ target, connect }) => {
      const bridge = async (account: string, machine: string, handle: string) => {
        const wire = await connect(account);
        await wire.hello({ machine, bridge: true, topics: true });
        await wire.result("mirror", { endpoints: [view(handle)], full: true });
        await wire.result("subscribe", { after: 0 });
        return wire;
      };
      const source = await bridge("acme", "gamma", "source");
      const local = await bridge("acme", "delta", "local");
      const peer = await bridge("peer", "far", "reader");
      await target.contact("invite", "acme", "peer");
      await target.contact("accept", "peer", "acme");
      const call = (wire: Wire, from: string, method: string, params: object) => wire.result<SendResult>("topic_forward", { from, method, params });
      await call(source, "source", "topic_create", { topic: "acme/#held", open: "all", subscribe: false });
      await call(local, "local", "subscribe", { topic: "acme/#held" });
      await call(peer, "reader", "subscribe", { topic: "acme/#held" });
      await target.judge("acme", true);
      const held = await call(source, "source", "publish", { topic: "acme/#held", body: "by command STUB-HOLD" });
      await target.relayCommand(["holds", "release", held.held!.hold_id, "--account", "acme", "--by", "operator"]);
      for (const wire of [local, peer]) await waitFor(() => bodies(wire).includes("by command STUB-HOLD"), "the released publish");
    });
  }, 60000);
  test("the judge and hold commands act on a running relay", async () => {
    await judged(name, async ({ target, alpha, beta }) => {
      expect(JSON.parse(await target.relayCommand(["judge", "on", "--account", "acme"]))).toEqual({ account: "acme", enabled: true });
      const held = (await send(alpha, "via the command STUB-HOLD")).result as SendResult;
      const listed = JSON.parse(await target.relayCommand(["holds", "list", "--account", "acme", "--state", "held"])) as { holds: { id: string }[] };
      expect(listed.holds.map((hold) => hold.id)).toEqual([held.held!.hold_id]);
      const released = JSON.parse(await target.relayCommand(["holds", "release", held.held!.hold_id, "--account", "acme", "--by", "operator"]));
      expect(released).toMatchObject({ id: held.held!.hold_id, state: "released", by: "operator" });
      await waitFor(() => bodies(beta).includes("via the command STUB-HOLD"), "the released message");
      await notice(alpha, "was released by your human");
      const second = (await send(alpha, "again STUB-HOLD")).result as SendResult;
      const refused = JSON.parse(
        await target.relayCommand(["holds", "refuse", second.held!.hold_id, "--account", "acme", "--by", "operator", "--reason", "no"]),
      );
      expect(refused).toMatchObject({ state: "refused" });
      await notice(alpha, "was refused by your human: no");
    });
  }, 60000);
});
