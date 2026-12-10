import { mkdirSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { MockServer } from "../src/data/mock-server";
import { Browser } from "./cdp";
import { serve } from "./serve";

/** screenshots of every page in both themes, on the mock source, for review */
const out = process.argv[2] ?? join(tmpdir(), "objectives-ui-shots");
const only = process.argv[3];
mkdirSync(out, { recursive: true });

const db = new MockServer().db;
const key = (title: string) => [...db.items.values()].find((i) => i.title.startsWith(title))!.short_id;
const view = db.views[1]!.id;

type Step = (b: Browser) => Promise<void>;
const press =
  (k: string, o: Parameters<Browser["key"]>[1] = {}): Step =>
  (b) =>
    b.key(k, o);
const hover =
  (sel: string): Step =>
  (b) =>
    b.eval(`document.querySelector(${JSON.stringify(sel)})?.dispatchEvent(new MouseEvent("mouseover", { bubbles: true }))`).then(() => {});

const PAGES: [string, string, Step[]?][] = [
  ["01-inbox", "/inbox"],
  ["02-my-issues", "/my"],
  ["03-decisions", "/decisions", [(b) => b.waitFor("document.querySelector('.dq-pane .agent-bar .who')")]],
  [
    "03b-decision-ask",
    "/decisions",
    [
      (b) => b.waitFor("document.querySelector('.dq-pane .ask-input input')"),
      (b) => b.eval("document.querySelector('.dq-pane .ask-input input').focus()"),
      (b) => b.type("Why are you blocked?"),
      press("Enter"),
      (b) => b.waitFor("document.querySelector('.dq-pane .ask-a:not(.pending)')", 8000),
    ],
  ],
  [
    "03c-decision-side-chat",
    "/decisions",
    [
      (b) => b.waitFor("document.querySelector('.dq-pane .agent-bar .who')"),
      (b) => b.eval("[...document.querySelectorAll('.dq-pane .agent-bar button')].find((x) => x.textContent.includes('Side chat')).click()"),
      (b) => b.waitFor("document.querySelectorAll('.drawer .msg').length >= 1", 8000),
      (b) => b.eval("document.querySelector('.drawer textarea').focus()"),
      (b) => b.type("What do the tests say, and what happens if we run compat on every engine?"),
      press("Enter"),
      (b) => b.waitFor("document.querySelectorAll('.drawer .msg.chat').length >= 2", 8000),
    ],
  ],
  [
    "03d-decision-sleeping-agent",
    "/decisions",
    [
      (b) => b.waitFor("document.querySelector('.dq-pane .agent-bar .who')"),
      (b) => b.eval("[...document.querySelectorAll('.dq-item')].find((x) => x.textContent.includes('p95 regression')).click()"),
      (b) => b.waitFor("document.querySelector('.dq-pane .wake-sleeping')", 8000),
    ],
  ],
  ["04-space-list", "/s/scp"],
  ["04b-space-list-1280", "/s/scp"],
  ["05-space-list-peek", `/s/scp?peek=${key("Objectives data model")}`],
  ["06-space-board", "/s/scp/board"],
  ["07-issue", `/issue/${key("p95 regression")}`],
  ["08-project", `/project/${key("Objectives")}`],
  ["09-projects", "/projects"],
  ["10-initiatives", "/initiatives"],
  ["11-initiative", `/initiatives/${key("Fleet x SCP")}`],
  ["12-cycles", "/s/scp/cycles"],
  ["13-roadmap", "/roadmap"],
  ["14-views", "/views"],
  ["15-view", `/views/${view}`],
  ["16-settings", "/settings/states/scp"],
  ["17-palette", "/s/scp", [press("j"), press("j"), press("k", { meta: true })]],
  ["18-create", "/s/scp", [press("c"), (b) => b.type("Wire the events channel")]],
  ["19-status-picker", "/s/scp", [press("j"), press("j"), press("j"), press("s")]],
  ["20-agent-picker", "/s/scp", [press("j"), press("j"), press("a")]],
  ["21-project-updates", `/project/${key("Relay workerd perf")}/updates`],
  ["22-settings-members", "/settings/members/scp"],
];

const server = await serve();
const b = await Browser.launch();
try {
  for (const dark of [false, true]) {
    await b.viewport(1440, 900, dark);
    for (const [name, path, steps] of PAGES) {
      if (only && !name.includes(only)) continue;
      await b.viewport(name.includes("1280") ? 1280 : 1440, name.includes("1280") ? 800 : 900, dark);
      await b.goto(`${server.url}${path}`);
      await b.waitFor("document.querySelector('.app')");
      await b.eval("document.fonts.ready.then(() => true)");
      await Bun.sleep(150);
      for (const s of steps ?? []) {
        await s(b);
        await Bun.sleep(120);
      }
      await Bun.sleep(150);
      await b.screenshot(join(out, `${name}-${dark ? "dark" : "light"}.png`));
      console.log(`${name}-${dark ? "dark" : "light"}.png`);
    }
  }
  void hover;
} finally {
  b.close();
  server.stop();
}
