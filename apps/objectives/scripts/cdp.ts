import { spawn } from "node:child_process";
import { existsSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";

const CANDIDATES = [
  process.env.CHROME,
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/usr/bin/google-chrome",
  "/usr/bin/chromium",
  "/usr/bin/chromium-browser",
].filter((x): x is string => !!x);

/** a headless Chrome over the DevTools protocol: enough to drive the app, measure it and screenshot it */
export class Browser {
  private ws!: WebSocket;
  private seq = 0;
  private pending = new Map<number, { ok(v: unknown): void; fail(e: Error): void }>();
  private constructor(
    private proc: ReturnType<typeof spawn>,
    private dir: string,
  ) {}

  static async launch(): Promise<Browser> {
    const bin = CANDIDATES.find((c) => existsSync(c));
    if (!bin) throw new Error("No Chrome found; set CHROME");
    const dir = mkdtempSync(join(tmpdir(), "obj-cdp-"));
    const proc = spawn(
      bin,
      [
        "--headless=new",
        "--remote-debugging-port=0",
        `--user-data-dir=${dir}`,
        "--no-first-run",
        "--no-default-browser-check",
        "--hide-scrollbars",
        "--force-color-profile=srgb",
        "about:blank",
      ],
      {
        stdio: "ignore",
      },
    );
    const b = new Browser(proc, dir);
    const file = join(dir, "DevToolsActivePort");
    for (let i = 0; i < 100 && !existsSync(file); i++) await Bun.sleep(100);
    const port = readFileSync(file, "utf8").split("\n")[0];
    const targets = (await (await fetch(`http://127.0.0.1:${port}/json/list`)).json()) as { type: string; webSocketDebuggerUrl: string }[];
    const page = targets.find((t) => t.type === "page")!;
    b.ws = new WebSocket(page.webSocketDebuggerUrl);
    await new Promise((r, j) => {
      b.ws.onopen = r;
      b.ws.onerror = j;
    });
    b.ws.onmessage = (m) => {
      const msg = JSON.parse(String(m.data)) as { id?: number; result?: unknown; error?: { message: string } };
      const p = msg.id === undefined ? undefined : b.pending.get(msg.id);
      if (!p) return;
      b.pending.delete(msg.id!);
      if (msg.error) p.fail(new Error(msg.error.message));
      else p.ok(msg.result);
    };
    await b.send("Page.enable");
    await b.send("Runtime.enable");
    return b;
  }

  send<T = unknown>(method: string, params: Record<string, unknown> = {}): Promise<T> {
    const id = ++this.seq;
    this.ws.send(JSON.stringify({ id, method, params }));
    return new Promise((ok, fail) => this.pending.set(id, { ok: ok as (v: unknown) => void, fail }));
  }

  async viewport(width: number, height: number, dark = false): Promise<void> {
    await this.send("Emulation.setDeviceMetricsOverride", { width, height, deviceScaleFactor: 2, mobile: false });
    await this.send("Emulation.setEmulatedMedia", {
      features: [
        { name: "prefers-color-scheme", value: dark ? "dark" : "light" },
        { name: "prefers-reduced-motion", value: "reduce" },
      ],
    });
  }

  async goto(url: string): Promise<void> {
    await this.send("Page.navigate", { url });
    await this.waitFor("document.readyState === 'complete'");
  }

  async eval<T = unknown>(expression: string): Promise<T> {
    const r = await this.send<{ result: { value: T }; exceptionDetails?: { text: string; exception?: { description?: string } } }>("Runtime.evaluate", {
      expression,
      awaitPromise: true,
      returnByValue: true,
    });
    if (r.exceptionDetails) throw new Error(r.exceptionDetails.exception?.description ?? r.exceptionDetails.text);
    return r.result.value;
  }

  async waitFor(expression: string, timeout = 10000): Promise<void> {
    const end = Date.now() + timeout;
    while (Date.now() < end) {
      if (await this.eval<boolean>(`!!(${expression})`).catch(() => false)) return;
      await Bun.sleep(50);
    }
    throw new Error(`Timed out waiting for ${expression}`);
  }

  async key(key: string, opts: { meta?: boolean; shift?: boolean; code?: string; text?: string } = {}): Promise<void> {
    const modifiers = (opts.meta ? 4 : 0) | (opts.shift ? 8 : 0);
    const text = opts.text ?? (key.length === 1 ? key : undefined);
    const base = {
      key,
      code: opts.code ?? (key.length === 1 ? `Key${key.toUpperCase()}` : key),
      modifiers,
      windowsVirtualKeyCode:
        key.length === 1 ? key.toUpperCase().charCodeAt(0) : ({ Enter: 13, Escape: 27, ArrowDown: 40, ArrowUp: 38, " ": 32 } as Record<string, number>)[key],
    };
    await this.send("Input.dispatchKeyEvent", { type: text && !opts.meta ? "keyDown" : "rawKeyDown", ...base, ...(text && !opts.meta ? { text } : {}) });
    await this.send("Input.dispatchKeyEvent", { type: "keyUp", ...base });
  }

  async type(text: string): Promise<void> {
    for (const ch of text) await this.key(ch);
  }

  async click(selector: string): Promise<void> {
    const box = await this.eval<{ x: number; y: number } | null>(
      `(() => { const r = document.querySelector(${JSON.stringify(selector)})?.getBoundingClientRect(); return r ? { x: r.left + r.width / 2, y: r.top + r.height / 2 } : null })()`,
    );
    if (!box) throw new Error(`No element ${selector}`);
    for (const type of ["mousePressed", "mouseReleased"])
      await this.send("Input.dispatchMouseEvent", { type, x: box.x, y: box.y, button: "left", clickCount: 1 });
  }

  async screenshot(path: string): Promise<void> {
    const r = await this.send<{ data: string }>("Page.captureScreenshot", { format: "png" });
    await Bun.write(path, Buffer.from(r.data, "base64"));
  }

  close(): void {
    try {
      this.ws.close();
    } catch {}
    this.proc.kill();
    try {
      rmSync(this.dir, { recursive: true, force: true });
    } catch {}
  }
}
