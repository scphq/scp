import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { codeOf, DUMMY_TOKEN, type Relay, startRelay } from "../../relay/test/harness";
import { Browser } from "../scripts/cdp";
import { build } from "../scripts/build";

/**
 * the app against the reference server: the hosted relay Worker with its real org hub, in Miniflare,
 * driven in headless Chrome over loopback. Runs with OBJ_E2E_HUB=1 on a tree where the hub serves objectives.
 */
const on = process.env.OBJ_E2E_HUB === "1";

class Jar {
  cookies = new Map<string, string>();
  csrf = "";
  constructor(readonly origin: string) {}
  header(): string {
    return [...this.cookies].map(([k, v]) => `${k}=${v}`).join("; ");
  }
  async go(path: string, init: RequestInit = {}): Promise<Response> {
    const res = await fetch(this.origin + path, {
      redirect: "manual",
      ...init,
      headers: { cookie: this.header(), ...(init.headers as Record<string, string>) },
    });
    for (const c of res.headers.getSetCookie()) {
      const [pair] = c.split(";");
      const at = pair!.indexOf("=");
      if (/Max-Age=0/.test(c)) this.cookies.delete(pair!.slice(0, at));
      else this.cookies.set(pair!.slice(0, at), pair!.slice(at + 1));
    }
    if ((res.headers.get("content-type") ?? "").startsWith("text/html")) {
      const m = /name="csrf" value="([^"]+)"|data-csrf="([^"]+)"/.exec(await res.clone().text());
      if (m) this.csrf = m[1] ?? m[2]!;
    }
    return res;
  }
  form(path: string, fields: Record<string, string>): Promise<Response> {
    return this.go(path, {
      method: "POST",
      headers: { "content-type": "application/x-www-form-urlencoded", origin: this.origin },
      body: new URLSearchParams({ ...fields, csrf: this.csrf }).toString(),
    });
  }
  rpc<T>(org: string, method: string, params: object): Promise<T> {
    return this.go(`/v1/obj/rpc?org=${org}`, {
      method: "POST",
      headers: { "content-type": "application/json", origin: this.origin, "x-csrf-token": this.csrf },
      body: JSON.stringify({ jsonrpc: "2.0", id: 1, method, params }),
    })
      .then((r) => r.json() as Promise<{ result?: T; error?: { message: string } }>)
      .then((r) => {
        if (r.error) throw new Error(r.error.message);
        return r.result as T;
      });
  }
}

describe.skipIf(!on)("e2e against the hub", () => {
  let relay: Relay;
  let origin: string;
  let jar: Jar;
  let b: Browser;

  beforeAll(async () => {
    const out = mkdtempSync(join(tmpdir(), "obj-hub-e2e-"));
    const { files, manifest } = await build();
    for (const [name, text] of Object.entries(files)) await Bun.write(join(out, name), text);
    await Bun.write(join(out, "manifest.json"), JSON.stringify(manifest));
    relay = await startRelay({ assets: out });
    origin = await relay.listening();
    jar = new Jar(origin.replace(/\/$/, ""));
    await jar.go("/sign-in");
    const since = relay.mails.length;
    await jar.form("/sign-in", { email: "e2e@example.com", "cf-turnstile-response": DUMMY_TOKEN });
    await jar.go("/sign-in/code");
    const code = codeOf(await relay.mailTo("e2e@example.com", since));
    await jar.form("/sign-in/code", { code });
    await jar.go("/orgs");
    await jar.form("/orgs", { handle: "e2eco", name: "E2E" });
    await jar.go("/orgs/e2eco/objectives");
    await jar.rpc("e2eco", "obj_space_create", { slug: "core", key: "CORE", name: "Core" });
    for (const title of ["First issue from the hub", "Second issue from the hub"])
      await jar.rpc("e2eco", "obj_create", { space: "e2eco/core", kind: "issue", title, state: "todo" });
    b = await Browser.launch();
    await b.viewport(1440, 900);
    const host = new URL(jar.origin).hostname;
    for (const [name, value] of jar.cookies) await b.send("Network.setCookie", { name, value, domain: host, path: "/" });
  }, 120_000);

  afterAll(async () => {
    b?.close();
    await relay?.dispose();
  });

  test("the app loads the hub's spaces and items", async () => {
    await b.goto(`${jar.origin}/orgs/e2eco/objectives/s/core`);
    await b.waitFor("document.querySelector('.app')", 20000);
    await b.waitFor("[...document.querySelectorAll('.row .title')].some((t) => t.textContent.includes('First issue from the hub'))", 20000);
  }, 60_000);

  test("create with C and change status with S, both stored on the hub", async () => {
    await b.goto(`${jar.origin}/orgs/e2eco/objectives/s/core`);
    await b.waitFor("document.querySelector('.row')", 20000);
    await b.key("c");
    await b.waitFor("document.activeElement?.classList.contains('dialog-title')");
    await b.type("Made in the browser");
    await b.key("Enter", { meta: true });
    await b.waitFor("location.search.startsWith('?peek=CORE-')", 20000);
    await b.click(".detail .prop-v[aria-label=Status]");
    await b.waitFor("document.querySelector('.pop input')");
    await b.type("progress");
    await b.key("Enter");
    await b.waitFor("document.querySelector('.detail .prop-v[aria-label=Status]')?.textContent.includes('In Progress')", 20000);
    const page = await jar.rpc<{ items: { title: string; state: string }[] }>("e2eco", "obj_items", { space: "e2eco/core", limit: 50 });
    expect(page.items.find((i) => i.title === "Made in the browser")?.state).toBe("in_progress");
  }, 60_000);

  test("a change made elsewhere reaches the open page over the obj=1 stream", async () => {
    await b.goto(`${jar.origin}/orgs/e2eco/objectives/s/core`);
    await b.waitFor("document.querySelector('.row')", 20000);
    await b.waitFor("document.querySelector('.side-foot')?.textContent.includes('live')", 20000);
    const items = await jar.rpc<{ items: { id: string; title: string }[] }>("e2eco", "obj_items", { space: "e2eco/core", limit: 50 });
    const second = items.items.find((i) => i.title === "Second issue from the hub")!;
    await jar.rpc("e2eco", "obj_update", { item: second.id, set: { title: "Renamed on the hub" } });
    await b.waitFor("[...document.querySelectorAll('.row .title')].some((t) => t.textContent.includes('Renamed on the hub'))", 20000);
  }, 60_000);
});
