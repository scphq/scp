import { afterAll, beforeAll, describe, expect, setDefaultTimeout, test } from "bun:test";
import { PROTOCOL, ROLLOUT_CLOSE } from "@scp-dev/core";
import { Browser, type Relay, startRelay } from "./harness";

setDefaultTimeout(30_000);

const SECRET = "rollout-test-secret";
let relay: Relay;
let origin: string;
let token: string;

beforeAll(async () => {
  relay = await startRelay({ bindings: { SCP_LIMITS: JSON.stringify({ bridgeHandshakes: 2 }), ROLLOUT_SECRET: SECRET } });
  origin = await relay.listening();
  const owner = new Browser(relay);
  await owner.signIn("rollout-owner@example.com");
  await owner.post("/orgs", { handle: "rollco" });
  await owner.get("/orgs/rollco/tokens");
  token = /scp_t_[A-Za-z0-9_-]{43}/.exec(await (await owner.post("/orgs/rollco/tokens", { name: "fleet" })).text())![0];
}, 30_000);

afterAll(async () => {
  await relay?.dispose();
});

type Frame = { id?: number; method?: string; params?: Record<string, unknown>; result?: Record<string, unknown>; error?: { message: string } };

/** a raw bridge socket that keeps every frame and its close */
class Link {
  readonly frames: Frame[] = [];
  closed: { code: number; reason: string } | null = null;
  private next = 1;
  private constructor(readonly ws: WebSocket) {
    ws.addEventListener("message", (event) => this.frames.push(JSON.parse(String(event.data)) as Frame));
    ws.addEventListener("close", (event) => {
      this.closed = { code: event.code, reason: event.reason };
    });
  }

  static async open(): Promise<Link> {
    const url = new URL("/v1/relay/ws", origin);
    url.protocol = url.protocol === "https:" ? "wss:" : "ws:";
    const ws = new WebSocket(url.toString(), { headers: { Authorization: `Bearer ${token}` } } as never);
    await new Promise<void>((resolve, reject) => {
      ws.addEventListener("open", () => resolve());
      ws.addEventListener("error", () => reject(new Error("the hub socket did not open")));
    });
    return new Link(ws);
  }

  send(method: string, params: object): number {
    const id = this.next++;
    this.ws.send(JSON.stringify({ jsonrpc: "2.0", id, method, params }));
    return id;
  }

  async answer(id: number): Promise<Frame> {
    return waitFor(() => this.frames.find((f) => f.id === id) ?? null, `answer ${id}`);
  }

  async hello(machine: string): Promise<Frame | null> {
    const id = this.send("hello", { protocol: PROTOCOL, machine, bridge: true });
    return waitFor(() => this.frames.find((f) => f.id === id) ?? (this.closed ? ({} as Frame) : null), `hello of ${machine}`).then((f) =>
      f.id === undefined ? null : f,
    );
  }
}

async function waitFor<T>(fn: () => T | Promise<T>, what: string, ms = 10_000): Promise<NonNullable<T>> {
  const deadline = Date.now() + ms;
  for (;;) {
    const value = await fn();
    if (value) return value as NonNullable<T>;
    if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
    await Bun.sleep(25);
  }
}

const admin = (body: object, secret = SECRET) =>
  relay.fetch("/v1/admin/rollout", {
    method: "POST",
    headers: { authorization: `Bearer ${secret}`, "content-type": "application/json" },
    body: JSON.stringify(body),
  });

describe("rollouts on the hosted relay", () => {
  test("a hub with bridgeHandshakes bridges still on their first mirror turns the next one away with a rollout notice and 4012", async () => {
    const first = await Link.open();
    const second = await Link.open();
    expect((await first.hello("box-a"))?.result?.machine).toBe("box-a");
    expect((await second.hello("box-b"))?.result?.machine).toBe("box-b");

    const third = await Link.open();
    expect(await third.hello("box-c")).toBeNull();
    await waitFor(() => third.closed, "the third bridge closed");
    expect(third.closed?.code).toBe(ROLLOUT_CLOSE);
    const notice = third.frames.find((f) => f.method === "rollout")?.params;
    expect(notice).toMatchObject({ poll_s: 5 });
    expect(typeof notice?.id).toBe("string");
    expect(notice?.jitter_s as number).toBeGreaterThanOrEqual(5);

    const again = await Link.open();
    expect((await again.hello("box-a"))?.result?.machine).toBe("box-a");
    await waitFor(() => first.closed, "the replaced bridge closed");
    expect(first.closed?.code).toBe(4000);

    const mirrored = await second.answer(second.send("mirror", { endpoints: [], full: true }));
    expect(mirrored.result).toEqual({ changed: 0 });
    const fourth = await Link.open();
    expect((await fourth.hello("box-c"))?.result?.machine).toBe("box-c");
    for (const link of [second, again, fourth]) link.ws.close();
  });

  test("the rollout status is cacheable, answers done without a rollout and follows the admin steps", async () => {
    const idle = await relay.fetch("/v1/rollout");
    expect(idle.status).toBe(200);
    expect(idle.headers.get("cache-control")).toBe("public, max-age=5");
    expect(await idle.json()).toMatchObject({ state: "done" });

    expect((await admin({ action: "begin", id: "r1", version: "v2", steps: 2 }, "wrong")).status).toBe(401);
    expect((await admin({ action: "step", id: "r0", step: 1 })).status).toBe(409);
    expect((await admin({ action: "pause", id: "r1" })).status).toBe(400);

    expect((await admin({ action: "begin", id: "r1", version: "v2", steps: 2 })).status).toBe(200);
    expect(await (await relay.fetch("/v1/rollout")).json()).toMatchObject({ id: "r1", state: "updating", version: "v2", step: 0, steps: 2 });
    expect((await admin({ action: "step", id: "r1", step: 1 })).status).toBe(200);
    expect(await (await relay.fetch("/v1/rollout")).json()).toMatchObject({ id: "r1", state: "updating", step: 1 });
    expect((await admin({ action: "done", id: "r1" })).status).toBe(200);
    expect(await (await relay.fetch("/v1/rollout")).json()).toMatchObject({ id: "r1", state: "done" });
    expect((await admin({ action: "step", id: "r1", step: 2 })).status).toBe(409);

    expect((await admin({ action: "begin", id: "r2", version: "v3", steps: 2 })).status).toBe(200);
    expect((await admin({ action: "step", id: "r1", step: 2 })).status).toBe(409);
    expect((await admin({ action: "done", id: "r1" })).status).toBe(409);
    expect((await admin({ action: "begin", id: "r2", version: "v3", steps: 2 })).status).toBe(409);
    expect((await admin({ action: "step", id: "r2", step: 2 })).status).toBe(200);
    expect((await admin({ action: "step", id: "r2", step: 1 })).status).toBe(409);
    expect((await admin({ action: "abort", id: "r2" })).status).toBe(200);
    expect(await (await relay.fetch("/v1/rollout")).json()).toMatchObject({ id: "r2", state: "aborted", version: "v3", step: 2 });
  });
});

describe("a relay without a rollout secret", () => {
  test("has no admin path and answers every status done", async () => {
    const plain = await startRelay();
    try {
      expect((await plain.fetch("/v1/admin/rollout", { method: "POST", body: "{}" })).status).toBe(404);
      expect(await (await plain.fetch("/v1/rollout")).json()).toMatchObject({ state: "done" });
    } finally {
      await plain.dispose();
    }
  });
});
