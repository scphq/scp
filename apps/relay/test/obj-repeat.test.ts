import { expect, test } from "bun:test";
import { join } from "node:path";
import { Browser, startRelay } from "./harness";

test("the hosted dashboard sees a repeated objectives callback once even if the first offer had no listeners", async () => {
  const relay = await startRelay({ entry: join(import.meta.dir, "worker/obj-repeat-entry.ts") });
  try {
    const owner = new Browser(relay);
    await owner.signIn("repeat-owner@example.com");
    await owner.post("/orgs", { handle: "repeatco" });
    const page = await (await owner.get("/orgs/repeatco")).text();
    const csrf = /name="csrf" value="([^"]+)"/.exec(page)![1]!;
    const cookie = [...owner.jar].map(([k, v]) => `${k}=${encodeURIComponent(v)}`).join("; ");
    const rpc = async (method: string, params: Record<string, unknown>) => {
      const res = await relay.fetch("/v1/obj/rpc?org=repeatco", {
        method: "POST",
        headers: { cookie, origin: relay.origin, "content-type": "application/json", "x-csrf-token": csrf },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
      });
      const body = (await res.json()) as { result: { id: string } };
      expect(body).toHaveProperty("result");
      return body.result.id;
    };
    await rpc("obj_space_create", { slug: "scp", key: "SCP" });
    const create = (title: string) => rpc("obj_create", { space: "scp", kind: "issue", title });
    const before = await create("before");
    const res = await relay.fetch("/orgs/repeatco/events?obj=1", { headers: { upgrade: "websocket", origin: relay.origin, cookie } });
    const ws = (res as Response & { webSocket: WebSocket & { accept(): void } }).webSocket;
    const items: string[] = [];
    const next = new Promise<void>((resolve) => {
      ws.addEventListener("message", (e) => {
        const frame = JSON.parse(String(e.data));
        if (frame.type !== "obj") return;
        if (items.some((id) => id !== before && id !== frame.event.item)) resolve();
        items.push(frame.event.item);
      });
    });
    ws.accept();
    const first = await create("first");
    const second = await create("second");
    await next;
    ws.close();
    expect(items).toEqual([before, first, second]);
  } finally {
    await relay.dispose();
  }
}, 30_000);
