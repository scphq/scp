import { afterAll, beforeAll, describe, expect, test } from "bun:test";
import { Browser } from "../scripts/cdp";
import { serve } from "../scripts/serve";

/**
 * the main flows in a real browser. Runs with OBJ_E2E=1; it serves the built app on the
 * mock source, or drives OBJ_E2E_URL (a relay or dashboard serving the app) when set.
 */
const on = process.env.OBJ_E2E === "1";

describe.skipIf(!on)("e2e", () => {
  let b: Browser;
  let base: string;
  let stop = () => {};

  beforeAll(async () => {
    if (process.env.OBJ_E2E_URL) base = process.env.OBJ_E2E_URL;
    else {
      const s = await serve();
      base = s.url;
      stop = s.stop;
    }
    b = await Browser.launch();
    await b.viewport(1440, 900);
  });
  afterAll(() => {
    b?.close();
    stop();
  });

  const open = async (path: string) => {
    await b.goto(`${base}${path}`);
    await b.waitFor("document.querySelector('.app')");
  };
  const text = (sel: string) => b.eval<string>(`document.querySelector(${JSON.stringify(sel)})?.textContent ?? ""`);

  test("G chords move between pages", async () => {
    await open("/inbox");
    await b.key("g");
    await b.key("d");
    await b.waitFor("location.pathname.endsWith('/decisions')");
    expect(await text(".bar .crumbs")).toContain("Decisions");
    await b.key("g");
    await b.key("r");
    await b.waitFor("location.pathname.endsWith('/roadmap')");
  });

  test("create an issue with C, then move it with S", async () => {
    await open("/s/scp");
    await b.key("c");
    await b.waitFor("document.activeElement?.classList.contains('dialog-title')");
    await b.type("Browser-made issue");
    await b.key("Enter", { meta: true });
    await b.waitFor("location.search.startsWith('?peek=SCP-')");
    expect(await text(".detail .d-title")).toBe("Browser-made issue");
    await b.click(".detail .prop-v[aria-label=Status]");
    await b.waitFor("document.querySelector('.pop input')");
    await b.type("review");
    await b.key("Enter");
    await b.waitFor("document.querySelector('.detail .prop-v[aria-label=Status]')?.textContent.includes('In Review')");
    expect(await text(".detail .decision")).toContain("Waiting on you");
  });

  test("palette search opens an issue", async () => {
    await open("/my");
    await b.key("k", { meta: true });
    await b.waitFor("document.querySelector('.palette input')");
    await b.type("p95 regression");
    await b.waitFor("document.querySelector('.palette .opt[data-active=true]')?.textContent.includes('p95')");
    await b.key("Enter");
    await b.waitFor("document.querySelector('.detail .d-title')?.textContent.includes('p95 regression')");
  });

  test("decide from the queue: context, ask the agent, side chat, approve", async () => {
    await open("/decisions");
    await b.waitFor("document.querySelector('.dq-pane .agent-bar .who')");
    expect(await text(".dq-pane .ctx-card.q")).toContain("asks");
    await b.eval("document.querySelector('.dq-pane .ask-input input').focus()");
    await b.type("Why are you blocked?");
    await b.key("Enter");
    await b.waitFor("document.querySelector('.dq-pane .ask-a:not(.pending)')", 8000);
    await b.eval("[...document.querySelectorAll('.dq-pane .agent-bar button')].find((x) => x.textContent.includes('Side chat')).click()");
    await b.waitFor("document.querySelectorAll('.drawer .msg.chat').length >= 1", 8000);
    await b.eval("document.querySelector('.drawer textarea').focus()");
    await b.type("What do the tests say?");
    await b.key("Enter");
    await b.waitFor("document.querySelectorAll('.drawer .msg.chat').length >= 2", 8000);
    await b.key("Escape");
    await b.waitFor("!document.querySelector('.drawer')");
    const before = await b.eval<number>("document.querySelectorAll('.dq-item').length");
    await b.eval("[...document.querySelectorAll('.dq-item')].find((d) => d.textContent.includes('Claims by endpoint id')).click()");
    await b.waitFor("document.querySelector('.dq-pane .d-title')?.textContent.includes('Claims by endpoint id')");
    await b.eval("[...document.querySelectorAll('.dq-pane .decide button')].find((x) => x.textContent === 'Approve').click()");
    await b.waitFor(`document.querySelectorAll('.dq-item').length === ${before - 1}`);
  }, 30000);

  test("10k issues: first paint and scrolling stay fast", async () => {
    const t0 = Date.now();
    await open("/s/scp?issues=10000");
    await b.waitFor("document.querySelector('.row')");
    const load = Date.now() - t0;
    await b.eval(`[...document.querySelectorAll('.seg [role=tab]')][2].click()`);
    const scroll = (frames: number) =>
      b.eval<number[]>(`new Promise((done) => {
      const el = document.querySelector('.content[role=listbox]');
      const times = [];
      let last;
      const step = (t) => {
        if (last !== undefined) times.push(t - last);
        last = t;
        el.scrollTop = el.scrollTop + 900 < el.scrollHeight - el.clientHeight ? el.scrollTop + 900 : 0;
        if (times.length < ${frames}) requestAnimationFrame(step);
        else done(times);
      };
      requestAnimationFrame(step);
    })`);
    const tall = await b.eval<number>("document.querySelector('.content[role=listbox]').scrollHeight");
    expect(tall).toBeGreaterThan(5000 * 36);
    const thread = async () =>
      (await b.send<{ metrics: { name: string; value: number }[] }>("Performance.getMetrics")).metrics.find((m) => m.name === "ThreadTime")!.value * 1000;
    const runs: { cpu: number; p95: number }[] = [];
    // at device scale 2 a software-rendering host's rasterisation, not the app, sets the frame time
    await b.send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 900, deviceScaleFactor: 1, mobile: false });
    await b.send("Performance.enable");
    try {
      await scroll(30);
      for (let run = 0; run < 3; run++) {
        const before = await thread();
        const frames = (await scroll(120)).sort((x, y) => x - y);
        runs.push({ cpu: ((await thread()) - before) / frames.length, p95: frames[Math.floor(frames.length * 0.95)]! });
      }
    } finally {
      await b.send("Performance.disable");
      await b.viewport(1440, 900);
    }
    const cpu = runs.map((r) => r.cpu).sort((x, y) => x - y)[1]!;
    const rows = await b.eval<number>("document.querySelectorAll('.row').length");
    console.log(
      `10k: load ${load} ms, main-thread cpu per scroll frame ${runs.map((r) => r.cpu.toFixed(1)).join("/")} ms (median ${cpu.toFixed(1)}), frame p95 ${runs.map((r) => r.p95.toFixed(1)).join("/")} ms, rows in DOM ${rows}`,
    );
    // CPU time, not frame intervals: a host busy with other jobs stretches the intervals, not the work a frame costs
    expect(cpu).toBeLessThan(34);
    expect(rows).toBeLessThan(120);
    expect(load).toBeLessThan(5000);
  }, 180_000);
});
