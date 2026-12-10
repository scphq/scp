import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Browser } from "../scripts/cdp";

/**
 * the app on local spaces: a broker of its own in a temporary state directory, the local server
 * `swarm dashboard` runs in front of it, and headless Chrome. Runs with OBJ_E2E_LOCAL=1 on a tree whose
 * broker serves objectives; it never touches the machine's own broker or state.
 */
const on = process.env.OBJ_E2E_LOCAL === "1";

describe.skipIf(!on)("e2e on local spaces", () => {
  let base: string;
  let token: string;
  let cookie: string;
  let b: Browser;
  let stop: () => Promise<void> = async () => {};

  const rpc = async <T>(method: string, params: object): Promise<T> => {
    const r = (await (
      await fetch(`${base}/v1/obj/rpc`, {
        method: "POST",
        headers: { authorization: `Bearer ${token}`, cookie, "content-type": "application/json" },
        body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
      })
    ).json()) as { result?: T; error?: { message: string } };
    if (r.error) throw new Error(r.error.message);
    return r.result as T;
  };

  beforeAll(async () => {
    const dir = mkdtempSync(join(tmpdir(), "obj-local-e2e-"));
    const { startBroker, connectBroker } = await import("../../../packages/broker/src/index");
    const broker = await startBroker({ dir, idleMs: 0, log: () => {} });
    const link = await connectBroker(dir);
    const hello = (await link.request("hello", { protocol: "scp/1", human: true, tty: true, capabilities: ["local_addresses"] })) as {
      endpoint: { id: string; address: string } | null;
      capabilities: string[];
    };
    const { createLocalDashboard } = await import("../../../packages/cli/src/objectives-local");
    const d = createLocalDashboard({
      link,
      me: { id: hello.endpoint?.id ?? "human", address: hello.endpoint?.address ?? null, name: "You" },
      capabilities: hello.capabilities,
      appDir: new URL("../dist/", import.meta.url),
    });
    const port = await d.listen("127.0.0.1", 0);
    base = `http://127.0.0.1:${port}`;
    const opened = await fetch(d.launchUrl("127.0.0.1"), { redirect: "manual" });
    cookie = opened.headers.getSetCookie()[0]!.split(";")[0]!;
    token = ((await (await fetch(`${base}/objectives/config.json`, { headers: { cookie } })).json()) as { token: string }).token;
    await rpc("obj_space_create", { slug: "mine", key: "MINE", name: "Mine" });
    await rpc("obj_create", { space: "local/mine", kind: "issue", title: "A local issue", state: "todo" });
    b = await Browser.launch();
    await b.viewport(1440, 900);
    const [name, value] = cookie.split("=") as [string, string];
    await b.send("Network.setCookie", { name, value, url: `${base}/`, path: "/" });
    stop = async () => {
      await d.close();
      await (broker as { close?: () => Promise<void> | void }).close?.();
    };
  }, 120_000);

  afterAll(async () => {
    b?.close();
    await stop();
  });

  test("the app shows local spaces and writes to them as the human", async () => {
    await b.goto(`${base}/objectives/s/mine`);
    await b.waitFor("[...document.querySelectorAll('.row .title')].some((t) => t.textContent.includes('A local issue'))", 20000);
    await b.key("c");
    await b.waitFor("document.activeElement?.classList.contains('dialog-title')");
    await b.type("Made on this machine");
    await b.key("Enter", { meta: true });
    await b.waitFor("location.search.startsWith('?peek=MINE-')", 20000);
    const page = await rpc<{ items: { title: string }[] }>("obj_items", { space: "local/mine", limit: 50 });
    expect(page.items.some((i) => i.title === "Made on this machine")).toBe(true);
  }, 60_000);

  test("a change made by another client shows up by polling", async () => {
    await b.goto(`${base}/objectives/s/mine`);
    await b.waitFor("document.querySelector('.row')", 20000);
    const page = await rpc<{ items: { id: string; title: string }[] }>("obj_items", { space: "local/mine", limit: 50 });
    const one = page.items.find((i) => i.title === "A local issue")!;
    await rpc("obj_update", { item: one.id, set: { title: "Renamed by another client" } });
    await b.waitFor("[...document.querySelectorAll('.row .title')].some((t) => t.textContent.includes('Renamed by another client'))", 20000);
  }, 60_000);
});
