import { afterAll, expect, test } from "bun:test";
import { Wire } from "./wire";

const server = Bun.serve({
  port: 0,
  fetch(request, server) {
    return server.upgrade(request) ? undefined : new Response("upgrade", { status: 426 });
  },
  websocket: {
    message(socket, text) {
      const { id } = JSON.parse(String(text)) as { id: number };
      socket.send(JSON.stringify({ jsonrpc: "2.0", id, result: { id } }));
    },
  },
});
afterAll(() => server.stop(true));

test("a call settles when its response arrives, so a scenario's sequential calls cost round trips, not poll intervals", async () => {
  const wire = await Wire.connect(`http://127.0.0.1:${server.port}`, "token");
  const started = performance.now();
  for (let i = 0; i < 200; i++) expect(await wire.result<{ id: number }>("echo")).toEqual({ id: i + 1 });
  expect(performance.now() - started).toBeLessThan(2000);
  await wire.close();
});

test("a call with no response times out with its method named", async () => {
  const silent = Bun.serve({
    port: 0,
    fetch: (request, s) => (s.upgrade(request) ? undefined : new Response("", { status: 426 })),
    websocket: { message() {} },
  });
  try {
    const wire = await Wire.connect(`http://127.0.0.1:${silent.port}`, "token");
    await expect(wire.call("quiet", {}, 100)).rejects.toThrow("timed out waiting for quiet response");
    await wire.close();
  } finally {
    silent.stop(true);
  }
});
