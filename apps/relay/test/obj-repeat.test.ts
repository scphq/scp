import { expect, test } from "bun:test";
import { join } from "node:path";
import { Browser, startRelay } from "./harness";

test("the hosted dashboard sees a repeated objectives callback once", async () => {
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
      expect(await res.json()).toHaveProperty("result");
    };
    await rpc("obj_space_create", { slug: "scp", key: "SCP" });
    const res = await relay.fetch("/orgs/repeatco/events?obj=1", { headers: { upgrade: "websocket", origin: relay.origin, cookie } });
    const ws = (res as Response & { webSocket: WebSocket & { accept(): void } }).webSocket;
    const seqs: number[] = [];
    const next = new Promise<void>((resolve) => {
      ws.addEventListener("message", (e) => {
        const frame = JSON.parse(String(e.data));
        if (frame.type !== "obj") return;
        if (seqs.length && frame.seq !== seqs[0]) resolve();
        seqs.push(frame.seq);
      });
    });
    ws.accept();
    for (const title of ["first", "second"]) await rpc("obj_create", { space: "scp", kind: "issue", title });
    await next;
    ws.close();
    expect(seqs.filter((seq) => seq === seqs[0])).toHaveLength(1);
  } finally {
    await relay.dispose();
  }
}, 30_000);
