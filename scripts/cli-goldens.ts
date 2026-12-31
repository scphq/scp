// Writes the option tables and the argument parsing goldens the native CLI is tested against; --check fails when they drifted.
import { deepStrictEqual, ok, strictEqual } from "node:assert";
import { spawnSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { CODEX_ACTION } from "../packages/cli/src/codex-hooks";
import { type Opened, OPTIONS, RelayUsage, type Values } from "../packages/cli/src/common";
import { hookClient } from "../packages/cli/src/hooks";
import {
  deliveryLines,
  fleetLine,
  groupText,
  hoistIdentity,
  holdsArgs,
  printEndpoints,
  printScope,
  printSummary,
  printTree,
  runVerb,
  type Snapshot,
  unlisted,
  unspawned,
  VERB_OPTIONS,
  VERBS,
} from "../packages/cli/src/main";
import { listLine } from "../packages/core/src/mcp-tools";
import type { EndpointView } from "../packages/core/src/protocol";
import { ObjectivesClient } from "../packages/core/src/obj-client";
import { objContextText, objEventLine, objLines } from "../packages/core/src/obj-text";
import { handbackLinks, handbackOps, spawnObjective } from "../packages/cli/src/obj-fleet";
import { applyImport, planImport, planLines } from "../packages/cli/src/obj-import";
import { type GhPr, prMeta, prSignal } from "../packages/cli/src/obj-prs";
import { ObjMock } from "./obj-golden-home";
import { objCall, type ObjVerb, resolveObjCall } from "../packages/cli/src/objectives";
import { printTable } from "../packages/cli/src/term";
import { topicCall, topicLines } from "../packages/cli/src/topics";

const root = join(import.meta.dir, "..");
const OPTIONS_FILE = join(root, "crates/scp-cli/src/options.json");
const PARSE_FILE = join(root, "crates/scp-cli/tests/fixtures/parse.json");
const FLEET_FILE = join(root, "crates/scp-cli/tests/fixtures/fleet.json");
const CLAUDE_BG_FILE = join(root, "crates/scp-cli/tests/fixtures/claude-bg.json");
const SCOPE_FILE = join(root, "crates/scp-cli/tests/fixtures/scope.json");
const OBJ_FILE = join(root, "crates/scp-cli/tests/fixtures/obj.json");

/** whole command lines after `swarm`; each runs through hoisting, util.parseArgs under Node and the verb's allowed flags */
const CASES: string[][] = [
  ["whoami"],
  ["whoami", "--json"],
  ["--as", "lane", "whoami"],
  ["--as=lane", "--human", "whoami", "--json"],
  ["--human", "--as", "x", "set-now", "a", "b"],
  ["--as", "whoami"],
  ["--as"],
  ["--json", "whoami"],
  ["whoami", "--as", "a", "--as", "b"],
  ["whoami", "--as=", "x"],
  ["whoami", "--as", "-x"],
  ["whoami", "-h", "extra"],
  ["whoami", "--help"],
  ["whoami", "--help=1"],
  ["whoami", "-hx"],
  ["whoami", "-xh"],
  ["whoami", "-h=1"],
  ["whoami", "-x"],
  ["whoami", "--nope"],
  ["whoami", "--no-json"],
  ["whoami", "--json=1"],
  ["whoami", "--json", "--wait", "5"],
  ["whoami", "--machine", "m"],
  ["whoami", "--cloud"],
  ["whoami", "--", "--json"],
  ["whoami", "-"],
  ["whoami", "--=x"],
  ["whoami", "--__proto__"],
  ["whoami", "--__proto__=x"],
  ["whoami", "--constructor"],
  ["whoami", "--ünï"],
  ["whoami", '--a"b'],
  ["set-now", "--as", "x", "fixing", "--json", "the", "build"],
  ["set-now", "--as", "-"],
  ["set-status", "done", "PR", "open", "--as=local/x"],
  ["set-status", "--harness", "--json"],
  ["set-status", "--harness", "codex", "--human"],
  ["set-title", ""],
  ["set-title", "--", "--as", "x"],
  ["event", "tool", "--tool", "Bash", "--summary", "ran tests"],
  ["event", "--tool=", "--summary"],
  ["event", "--attach", "a"],
  ["send", "x", "--attach", "a", "--attach=b", "--attach", "c"],
  ["send", "--attach"],
  ["log", "--scope", "x"],
  ["log", "--scope=x"],
  ["list", "--scope", "x"],
  ["admin", "--tree", "local/a"],
  ["admin", "--tree"],
  ["list", "--tree", "--all"],
  ["list"],
  ["list", "foo"],
  ["find"],
  ["find", "index", "docs"],
  ["find", "index docs", "--all", "--json"],
  ["find", "docs", "--roots"],
  ["find", "docs", "--contacts"],
  ["find", "docs", "--tree"],
  ["daemon"],
  ["daemon", "--idle", "10m", "--policy", "p.json"],
  ["daemon", "stop"],
  ["daemon", "restart", "--json"],
  ["daemon", "--idle"],
  ["daemon", "--as", "x"],
  ["spawn-env", "--name", "n", "--peek", "local", "--allow", "a", "--allow", "b"],
  ["inbox", "--wait", "-1"],
  ["inbox", "--wait=-1"],
  ["whoami", "--cloud", "--json", "--bogus"],
  ["whoami", "--json", "--json"],
  ["whoami", "--as", "a", "--human", "--harness", "h", "--machine=m"],
  ["rules", "set", "--allow", "a", "--allow=b,c", "--scope", "tree", "--in", "x"],
  ["rules", "widen", "local/a", "--out"],
  ["group", "create", "g", "--rules", "a,b", "--json"],
  ["group", "ls", "--all"],
  ["admin", "grant", "local/a", "--tree", "local/r", "--group", "g"],
  ["holds", "refuse", "h", "--reason", "no", "--redacted"],
  ["holds", "ls", "--all", "--reason="],
  ["peek", "local/a", "--turns", "2", "--full", "--who"],
  ["peek", "--turns"],
  ["set-peek", "on", "--all"],
  ["spawn-env", "--json"],
  ["spawn-env", "--title", "a b", "--scope", "tree", "--group", "g", "--ttl", "1h", "--under", "local/x"],
  ["obj", "new", "fix it", "--space", "local/scp", "--prio", "high", "--label", "a,b", "--json"],
  ["obj", "ls", "state:todo", "agent:me", "--view", "my", "--limit", "5"],
  ["obj", "set", "SCP-1", "--if-version", "3", "--as", "w"],
  ["obj", "close", "SCP-1", "--canceled", "--comment", "dup"],
  ["obj", "inbox", "--read-all", "--unread"],
  ["obj", "new", "x", "--bogus"],
  ["space", "member", "local/scp", "local/w", "--role", "guest", "--tree"],
  ["initiative", "link", "SCP-1", "SCP-2", "--rm"],
  ["cycle", "new", "local/scp", "2026-12-14", "2026-12-27", "--name", "c1"],
];

const NODE_PARSE = `
const { parseArgs } = require("node:util")
const input = JSON.parse(require("node:fs").readFileSync(0, "utf8"))
const out = input.cases.map(({ verb, rest }) => {
  try {
    const { values, positionals } = parseArgs({ args: rest, options: { ...input.options, ...input.verbOptions[verb] }, allowPositionals: true, strict: true })
    return { values: Object.entries(values), positionals }
  } catch (error) {
    return { error: error.message }
  }
})
process.stdout.write(JSON.stringify(out))
`;

type Parsed = { values: [string, unknown][]; positionals: string[] } | { error: string };

function goldens(): string {
  const hoisted = CASES.map((argv) => {
    const [verb, ...rest] = hoistIdentity(argv);
    return { argv, verb: verb ?? "", rest };
  });
  const known = hoisted.filter((item) => VERBS[item.verb]);
  const node = spawnSync("node", ["-e", NODE_PARSE], {
    input: JSON.stringify({ options: OPTIONS, verbOptions: VERB_OPTIONS, cases: known }),
    encoding: "utf8",
  });
  if (node.status !== 0) throw new Error(`node failed: ${node.stderr}`);
  const parsed = JSON.parse(node.stdout) as Parsed[];
  const rows = hoisted.map(({ argv, verb, rest }) => {
    const at = known.findIndex((item) => item.argv === argv);
    if (at < 0) return { argv, verb, rest, unknown: true };
    const result = parsed[at]!;
    if ("error" in result) return { argv, verb, error: result.error };
    const extra = result.values.find(([key]) => !(VERBS[verb] as string[]).includes(key));
    if (extra && !result.values.some(([key]) => key === "help")) return { argv, verb, error: `swarm ${verb} does not take --${extra[0]}` };
    return { argv, verb, values: result.values, positionals: result.positionals };
  });
  return `[\n${rows.map((row) => JSON.stringify(row)).join(",\n")}\n]\n`;
}

function tables(): string {
  return `${JSON.stringify({ options: OPTIONS, verb_options: VERB_OPTIONS, verbs: VERBS }, null, 2)}\n`;
}

/** the lines `run` prints, through console.log or stdout */
function printed(run: () => unknown): { lines: string[]; result: unknown } {
  const lines: string[] = [];
  const log = console.log;
  const write = process.stdout.write;
  console.log = (line: string) => lines.push(`${line}\n`);
  process.stdout.write = ((chunk: string) => {
    lines.push(chunk);
    return true;
  }) as typeof process.stdout.write;
  try {
    const result = run();
    return { lines: lines.join("").split("\n").slice(0, -1), result };
  } finally {
    console.log = log;
    process.stdout.write = write;
  }
}

const HOME = "/home/u";
const at = "a while ago";
const agent = (address: string, extra: Record<string, unknown> = {}) => ({
  id: `ep_${address}`,
  address,
  kind: "agent",
  harness: "codex",
  cwd: null,
  labels: {},
  title: null,
  presence: "online",
  status: null,
  parent: null,
  wake: null,
  ...extra,
});
const human = { id: "ep_me", address: "local/", kind: "human", harness: "human", cwd: null, labels: {}, title: null, presence: "offline", status: null };
const FLEET = [
  human,
  agent("local/lead", {
    title: "Lead — ünïcode 😀",
    labels: { role: "lead", "10": "x", machine: "laptop", a: "b" },
    status: { state: "working", note: 'fix "it" \\ now' },
    cwd: `${HOME}/src/app`,
    wake: "spawn",
  }),
  agent("local/kid", {
    parent: "local/lead",
    status: { state: "blocked", note: "ci red" },
    cwd: HOME,
    scope: "tree",
    runner: { name: "tmux", attach: "tmux attach -t kid" },
  }),
  agent("local/grandkid", { parent: "local/kid", harness: "claude-code", presence: "idle", status: { state: "waiting", note: "" }, peekable: "local" }),
  agent("local/w_1", { harness: "claude-code", title: "日本語", labels: { lane: "a" }, status: { state: "waiting", note: "review" } }),
  agent("local/w-2", { harness: "claude-code", presence: "hibernated", cwd: "/elsewhere" }),
  agent("local/Zed", { harness: "grok", presence: "offline", status: { state: "done", note: "x" }, labels: { machine: "desk" } }),
  agent("local/old", { presence: "offline", historic: true }),
  agent("local/far", { labels: { machine: "Apex" }, harness: "pi", parent: "local/far" }),
  agent("local/loop-a", { parent: "local/loop-b" }),
  agent("local/loop-b", { parent: "local/loop-a" }),
];
const ME = FLEET[2];
const CODED = [
  agent("local/claude-3fa9c2", { harness: "claude-code", status: { state: "working", note: "" } }),
  agent("local/codex-075ea1-2", { parent: "local/claude-3fa9c2" }),
  agent("local/codex-81bd20", { parent: "local/claude-3fa9c2", title: "Index docs" }),
  agent("local/claude-facade", { harness: "claude-code" }),
];
const HOOKS = [
  agent("local/z", { hook_note: "no_hook_reported" }),
  agent("local/a", { presence: "idle", hook_note: "no_hook_reported", status: { state: "waiting", note: "review" } }),
  agent("local/b"),
];

async function fleetOutput(verb: "find" | "list", words: string[], result: object, me: object | null, json: boolean) {
  const client = {
    async request<T>(method: string): Promise<T> {
      if (method !== "list") throw new Error(`unexpected method ${method}`);
      return result as T;
    },
    onNotification() {},
    close() {},
  };
  const opened = { client, me: me as Opened["me"], capabilities: ["agent_search"], where: "", broker: null, bound: null };
  const write = process.stdout.write;
  let output = "";
  process.stdout.write = ((chunk: string) => {
    output += chunk;
    return true;
  }) as typeof process.stdout.write;
  try {
    await runVerb(opened, verb, { json }, words, HOME);
    return output;
  } finally {
    process.stdout.write = write;
  }
}

function fleetCells(header: string, row: string) {
  const columns = [...header.matchAll(/\S+/g)];
  return Object.fromEntries(columns.map((column, i) => [column[0], row.slice(column.index, columns[i + 1]?.index).trim()]));
}

async function fleetGoldens(): Promise<string> {
  const saved = process.env.HOME;
  process.env.HOME = HOME;
  try {
    const tables = [
      [
        ["A", "B", ""],
        ["😀x", "é", ""],
      ],
      [
        ["X", "Y"],
        ["a ", "b "],
        ["", ""],
      ],
    ].map((rows) => ({ rows, lines: printed(() => printTable(rows)).lines }));
    const views = [
      { fleet: FLEET, me: null },
      { fleet: FLEET, me: ME },
      { fleet: FLEET.slice(0, 3), me: human },
      { fleet: [human], me: null },
      { fleet: HOOKS, me: null },
      { fleet: CODED, me: CODED[0] },
    ].map(({ fleet, me }) => {
      const { shown, hidden, historic } = unlisted(fleet as never[], false);
      return {
        fleet,
        me,
        endpoints: printed(() => printEndpoints(fleet as never[], me as never, "laptop")).lines,
        tree: printed(() => printTree(fleet as never[], me as never)).lines,
        unlisted: { shown: (shown as { address: string }[]).map((e) => e.address), hidden, historic },
        unspawned: [...unspawned(fleet as never[], me as never)].sort(),
      };
    });
    const labels = { machine: "desk" };
    const delivery = agent("local/a", { labels, harness: "shell", status: { state: "working", note: "check  docs" }, delivery_note: "no_push" });
    const ranked = [
      agent("local/z", { labels, harness: "cli", title: 'Index "docs"', cwd: `${HOME}/docs`, presence: "offline", hook_note: "no_hook_reported" }),
      delivery,
    ];
    const single = { endpoints: [delivery], omitted: 0 };
    const acrossHarnesses = {
      endpoints: [
        agent("local/docs", { labels, harness: "shell", title: "Check links", delivery_note: "no_push" }),
        agent("local/a", { labels, harness: "cli", title: "Index docs", parent: "local/docs", cwd: `${HOME}/docs` }),
      ],
      omitted: 0,
    };
    const find = [];
    for (const result of [
      { endpoints: ranked, omitted: 0 },
      { endpoints: ranked.slice(0, 1), omitted: 0 },
      single,
      acrossHarnesses,
      { endpoints: [], omitted: 0 },
      { endpoints: [], omitted: 0, more_in_all: true },
      { endpoints: Array.from({ length: 10 }, (_, i) => agent(`local/build${i}`, { labels })), omitted: 3 },
    ]) {
      const me = { id: "ep_local/a" };
      const text = await fleetOutput("find", ["docs"], result, me, false);
      if (result === single) {
        const listed = await fleetOutput("list", [], { endpoints: single.endpoints }, me, false);
        const [header, , harness, row, note] = listed.split("\n");
        const [, findHeader, findRow, findNote] = text.split("\n");
        deepStrictEqual(fleetCells(findHeader!, findRow!), { ...fleetCells(header!, row!), HARNESS: harness!.trim() });
        ok(note);
        strictEqual(findNote, note);
      }
      if (result === acrossHarnesses) {
        const lines = text.split("\n");
        for (const [i, e] of acrossHarnesses.endpoints.entries()) strictEqual(lines[i + 2]!.split(" ")[0], e.address);
      }
      const json = await fleetOutput("find", ["docs"], result, me, true);
      find.push({ result, me, text, json });
    }
    const roster = { endpoints: [agent("local/old", { harness: "cli", presence: "offline" })] };
    const list = await fleetOutput("list", [], roster, null, true);
    if (list !== (await fleetOutput("list", ["foo"], roster, null, true))) throw new Error("list foo differs from list");
    const summaries = [
      {
        snapshot: { endpoints: FLEET, activity: [], unread: { "local/w-2": 2, "local/kid": 0, "local/Zed": 1, "local/a_b": 3, "10": 1 } },
        me: null,
        all: false,
      },
      { snapshot: { endpoints: FLEET, activity: [] }, me: ME, all: true },
      { snapshot: { endpoints: [human], activity: [] }, me: human, all: false },
      { snapshot: { endpoints: HOOKS, activity: [] }, me: null, all: false },
      { snapshot: { endpoints: CODED, activity: [] }, me: CODED[0], all: false },
      { snapshot: { endpoints: HOOKS, activity: [], broker: { hooks: { late: 3, abandoned: 1 } } }, me: null, all: false },
      { snapshot: { endpoints: FLEET, activity: [] }, me: { ...ME, title: 'say "hi"', harness: null }, all: false },
      { snapshot: { endpoints: [], activity: [], broker: { hooks: { late: 3, abandoned: 1 } } }, me: null, all: false },
      { snapshot: { endpoints: [], activity: [], broker: { hooks: { late: 0, abandoned: 0 } } }, me: null, all: false },
      { snapshot: { endpoints: [], activity: [], broker: { hooks: { abandoned: " 2 " } } }, me: null, all: false },
      { snapshot: { endpoints: [], activity: [], broker: { hooks: { late: "0", abandoned: -1 } } }, me: null, all: false },
    ].map(({ snapshot, me, all }) => {
      const { lines, result } = printed(() => printSummary(snapshot as unknown as Snapshot, me as never, all, CODEX_ACTION));
      return { snapshot, me, all, lines, quotes: result };
    });
    const unreported = agent("local/a", { hook_note: "no_hook_reported" }) as EndpointView;
    const row: EndpointView = { ...unreported, delivery_note: "no_push" };
    const snapshot: Snapshot = { endpoints: [unreported], activity: [], broker: { hooks: { late: 3, abandoned: 1 } } as Snapshot["broker"] };
    const remedies = deliveryLines([row]);
    const notes = {
      row,
      snapshot,
      endpoints: [...printed(() => printEndpoints([row], null, "laptop")).lines, ...remedies],
      tree: [...printed(() => printTree([row], null)).lines, ...remedies],
      status: [...printed(() => printSummary(snapshot, null, false, CODEX_ACTION)).lines, ...deliveryLines([row], snapshot.endpoints)],
      relay_list: listLine(row),
    };
    const events = [
      { at, type: "presence", endpoint: "local/a", presence: "online", harness: "pi" },
      { at, type: "presence", endpoint: "local/a", presence: "offline" },
      { at, type: "message", from: "local/a", to: ["local/b", "local/c"], kind: "ask", id: "msg_1", hop: 2 },
      { at, type: "message", from: "local/a", to: ["local/b"], kind: "message", id: "msg_2", hop: 0 },
      { at, type: "status", endpoint: "local/a", status: { state: "waiting", note: 'on "x"' } },
      { at, type: "status", endpoint: "local/a", status: null },
      { at, type: "activity", endpoint: "local/a", agent: "Plan 9a", kind: "tool", tool: "Edit", summary: "did \\ it" },
      { at, type: "activity", endpoint: "local/a", agent: null, kind: "turn", tool: null, summary: "" },
      { at, type: "lagged", z: { "2": 1, b: [1.5, null] } },
    ].map((event) => ({ event, line: fleetLine(event) }));
    const words = [
      "b",
      "B",
      "a-b",
      "ab",
      "a_b",
      "aB",
      "Ab",
      "a1",
      "a.b",
      "local/x",
      "local/X",
      "me-x",
      "a",
      "A",
      "local/a/b",
      "local/a-b",
      "~",
      "$",
      " x",
      "x y",
      "local/10",
      "aé",
      "áe",
      "aë",
      "AE",
      "aÉ",
      "aez",
      "æa",
      "aeb",
      "Æ",
      "SS",
      "ssa",
      "ßa",
      "sß",
      "st",
      "local/9",
      "é",
      "è",
      "ê",
      "ë",
      "É",
      "ecl",
      "éclair",
      "eclair",
      "Éclair",
      "zulu",
      "ä",
      "ñ",
      "ö",
      "ø",
      "ß",
      "ss",
      "ü",
      "ç",
      "ÿ",
      "Å",
      "å",
      "æ",
      "ae",
      "Ærø",
      "Ñu",
      "ìo",
      "Óz",
      "õ",
    ];
    const sorted = [...words].sort((a, b) => a.localeCompare(b));
    const hooks = [
      "[ -x '/opt/scp-hook' ] && exec '/opt/scp-hook' swarm hook claude || exec swarm hook claude",
      "[ -x '/opt/scp-hook' ] && exec '/opt/scp-hook' swarm hook claude || exec swarm hook codex",
      "/opt/bin/scp-hook swarm hook codex",
      "/opt/bin/scp-hook/ node cli.js hook codex",
      "swarm hook claude",
      "'open",
      ["/bin/sh", "-c", '[ -x "$0" ] && exec "$0" "$@"; exec "$@"', "/opt/scp-hook", "swarm", "hook", "agy"],
      ["/opt/scp-hook", "swarm", "hook"],
      ["/opt/scp-hook", 1, "hook"],
      42,
    ].map((command) => ({ command, client: hookClient(command) ?? null }));
    return `${JSON.stringify({ tables, views, find, list: { roster, json: list }, summaries, notes, events, sorted, hooks }, null, 2)}\n`;
  } finally {
    process.env.HOME = saved;
  }
}

/** what `topicCall` returns for `words`, or the usage error it throws */
function topicCase(verb: string, words: string[], values: Values) {
  try {
    return { verb, words, values, call: topicCall(verb, values, words) };
  } catch (error) {
    if (!(error instanceof RelayUsage)) throw error;
    return { verb, words, values, error: error.message };
  }
}

/** what `holdsArgs` returns for `words`, or the usage error it throws */
function holdsCase(words: string[], values: Values) {
  try {
    return { words, values, args: holdsArgs(values, words) };
  } catch (error) {
    if (!(error instanceof RelayUsage)) throw error;
    return { words, values, error: error.message };
  }
}

function scopeGoldens(): string {
  const views = [
    { address: "local/a", preset: "open", tree: "local/a", parent: null, depth: 0, rules: {}, caps: [], groups: [] },
    {
      address: "local/kid",
      preset: "custom",
      tree: "local/r",
      parent: "local/r",
      depth: 2,
      rules: { in: [], out: ["ep:b", "*"] },
      caps: [
        { id: "cap_1", dir: "in", by: "local/r", sels: [{ sel: "tree:parent" }, { sel: "ep:x", via: "local/r" }] },
        { id: "group:g:out", dir: "out", by: "group:g", sels: [] },
      ],
      groups: ["g", "ünï"],
    },
  ].map((view) => ({ view, lines: printed(() => printScope(view as never)).lines }));
  const groups = [
    [],
    [
      { name: "g", owner: "local/a", members: 1, pinned: true, policy: false },
      { name: "h", owner: "local/b", members: 0, pinned: false, policy: true, ignored: "no such tree" },
    ],
    { name: "g", dropped: true },
    { name: "g", endpoint: "local/a", member: true },
    { name: "g", endpoint: "local/a", member: false },
    { name: "g", owner: "local/a", tree: null, pinned: false, members: [], rules: {} },
    {
      name: "g",
      owner: "local/a",
      tree: "local/r",
      pinned: true,
      members: ["local/a", "local/b"],
      rules: { in: [{ sel: "ep:a", via: "local/r" }, { sel: "*" }], out: [] },
    },
    { z: 1, "2": [true], a: { y: null, b: "é" } },
    null,
  ].map((result) => ({ result, text: groupText(result) }));
  const holds = [
    [[], {}],
    [["ls", "h"], {}],
    [["show"], {}],
    [["nope", "h"], {}],
    [["show", "h", "x"], {}],
    [["show", "h"], { redacted: true }],
    [["release", "h"], { redacted: true, reason: "x" }],
    [["release", "h"], { all: true }],
    [["refuse", "h"], {}],
    [["refuse", "h"], { reason: " \t\n" }],
    [["refuse", "h"], { reason: "spam" }],
    [["ls"], { all: true }],
    [[""], {}],
  ].map(([words, values]) => holdsCase(words as string[], values as Values));
  const topics = [
    ["topic", [], {}],
    ["topic", ["ls", "news"], {}],
    ["topic", ["ls"], { all: true }],
    ["topic", ["nope", "news"], {}],
    ["topic", ["toString", "news"], {}],
    ["topic", ["create"], {}],
    ["topic", ["create", "news"], {}],
    ["topic", ["create", "#news"], { open: true, restricted: true, retain: "5", "no-sub": true }],
    ["topic", ["create", "acme/news"], { retain: "x" }],
    ["topic", ["create", "news"], { pub: true }],
    ["topic", ["create", "news", "x"], {}],
    ["topic", ["add", "news"], {}],
    ["topic", ["add", "local/#news", "rev"], { pub: true, "no-sub": true }],
    ["topic", ["add", "news", "rev"], { rm: true }],
    ["topic", ["add", "news", "rev"], { rm: true, pub: true }],
    ["topic", ["open", "news"], {}],
    ["topic", ["open", "news"], { all: true }],
    ["topic", ["open", "news", "tree"], { all: true }],
    ["topic", ["open", "news", "group:qa"], { unrestricted: true, retain: "0" }],
    ["topic", ["open", "news"], { restricted: true, unrestricted: true }],
    ["topic", ["rm", "news"], {}],
    ["topic", ["rm"], {}],
    ["sub", [], {}],
    ["sub", ["news"], {}],
    ["sub", ["news"], { replay: true }],
    ["sub", ["news", "3"], { replay: true }],
    ["sub", ["news", "x"], { replay: true }],
    ["sub", ["news", "3"], {}],
    ["sub", ["news"], { mute: true }],
    ["sub", ["news"], { unmute: true }],
    ["sub", ["news"], { mute: true, unmute: true }],
    ["sub", ["news"], { mute: true, replay: true }],
    ["unsub", ["acme/#news"], {}],
    ["unsub", ["news", "x"], {}],
  ].map(([verb, words, values]) => topicCase(verb as string, words as string[], values as Values));
  const topic = { topic: "local/#news", owner: "local/a", access: "private", publish: "subscribers", retain: 0, subscribers: 1, rate_1m: 0, subscribed: false };
  const topicTexts = [
    ["topics", { topics: [] }],
    ["topics", { topics: [topic, { ...topic, subscribed: true, muted: true, behind: 2 }] }],
    [
      "topic_open",
      {
        ...topic,
        access: "group:qa",
        publish: "restricted",
        retain: 5,
        subscribers: 3,
        rate_1m: 12,
        subscribed: true,
        muted: false,
        behind: 0,
        members: [
          { address: "local/b", publish: true },
          { address: "local/c", publish: false },
        ],
      },
    ],
    ["topic_rm", { removed: "local/#news" }],
    ["subscribe", { topic: "local/#news", cursor: 3, replayed: 0 }],
    ["subscribe", { topic: "local/#news", cursor: 3, replayed: 1 }],
    ["subscribe", { topic: "local/#news", cursor: 3, replayed: 2 }],
    ["unsubscribe", { unsubscribed: true }],
    ["unsubscribe", { unsubscribed: false }],
    ["mute", { topic: "local/#news", muted: true }],
    ["mute", { topic: "local/#news", muted: false }],
    ["publish", { id: "hold_1", topic: "local/#news", held: { hold_id: "hold_1", side: "local" } }],
    [
      "publish",
      {
        id: "msg_1",
        topic: "local/#news",
        reached: 2,
        queued: 1,
        refused: 1,
        refusals: [{ address: "local/b", code: "rate_limited" }],
        redacted: { n: 1, kinds: ["email"] },
      },
    ],
  ].map(([method, result]) => ({ method, result, lines: topicLines(method as string, result) }));
  return `${JSON.stringify({ views, groups, holds, topics, topic_texts: topicTexts }, null, 2)}\n`;
}

/** the claude-bg goldens, printed under UTC so `ps` start times read the same on every machine */
function claudeBgGoldens(): string {
  const run = spawnSync(process.execPath, [join(import.meta.dir, "claude-bg-goldens.ts")], {
    encoding: "utf8",
    env: { ...process.env, TZ: "UTC" },
    maxBuffer: 1 << 26,
  });
  if (run.status !== 0) throw new Error(run.stderr);
  return run.stdout;
}

/** argv after swarm for the objectives goldens: each is parsed as the CLI parses it, then built by `objCall` */
const OBJ_CASES: string[][] = [
  ["obj"],
  ["obj", "ls", "state:todo,in_progress", "agent:me", "--view", "decisions", "--limit", "20", "--cursor", "c", "--all"],
  ["obj", "ls", "--limit", "x"],
  [
    "obj",
    "new",
    "fix the parser",
    "--space",
    "local/scp",
    "--prio",
    "High",
    "--label",
    " bug , cli,",
    "--due",
    "2026-12-24",
    "--estimate",
    "1.50",
    "--owner",
    "me",
    "--state",
    "todo",
  ],
  ["obj", "new", "child", "--parent", "SCP-1", "--kind", "project", "--status", "planned", "--start", "none", "--target", "2027-01-01"],
  ["obj", "new", "x", "--parent", "SCP-1", "--status", "planned"],
  ["obj", "new", "x"],
  ["obj", "new", "x", "--space", ""],
  ["obj", "new", "x", "--parent", "SCP-1", "--kind", "initiative"],
  ["obj", "new", "x", "--space", "s", "--kind", "epic"],
  ["obj", "new", "x", "--space", "s", "--prio", "constructor"],
  ["obj", "new", "x", "--space", "s", "--prio", "5"],
  ["obj", "new", "x", "--space", "s", "--due", "2026-1-1"],
  ["obj", "new", "x", "--space", "s", "--estimate", "1234567"],
  ["obj", "new", "x", "--space", "s", "--estimate", "none", "--label", "none", "--agent", "none", "--cycle", "current"],
  ["obj", "new", "x", "--space", "s", "--health", "on_track"],
  ["obj", "new", "x", "y", "--space", "s"],
  ["obj", "show", "SCP-1", "--links", "--comments", "--events", "--children"],
  ["obj", "show"],
  ["obj", "claim", "SCP-1", "--release"],
  ["obj", "claim", "SCP-1", "--steal"],
  ["obj", "claim", "SCP-1", "--release", "--steal"],
  ["obj", "set", "SCP-1", "--prio", "0", "--title", "", "--if-version", "4"],
  ["obj", "set", "SCP-1"],
  ["obj", "set", "SCP-1", "--if-version=-1", "--state", "todo"],
  ["obj", "mv", "SCP-1", "in_review"],
  ["obj", "mv", "SCP-1"],
  ["obj", "close", "SCP-1"],
  ["obj", "close", "SCP-1", "--comment", "shipped in v1.2"],
  ["obj", "comment", "SCP-1", "done in #12", "--reply-to", "cmt_1"],
  ["obj", "comment", "SCP-1", "x", "--reply-to", ""],
  ["obj", "link", "SCP-1", "https://github.com/a/b/pull/7"],
  ["obj", "link", "SCP-1", "https://github.com/a/b/commit/abcdef0123"],
  ["obj", "link", "SCP-1", "https://github.com/a/b/releases/tag/v1.0.0", "--title", "v1"],
  ["obj", "link", "SCP-1", "https://github.com/a/b/commit/abc"],
  ["obj", "link", "SCP-1", "scp:branch/main", "--kind", "doc"],
  ["obj", "link", "SCP-1", "ftp://x"],
  ["obj", "link", "SCP-1", "https://a b"],
  ["obj", "link", "SCP-1", "https://x", "--kind", "video"],
  ["obj", "link", "SCP-1", "--blocks", "SCP-2"],
  ["obj", "link", "SCP-1", "--blocked-by", "SCP-2"],
  ["obj", "link", "SCP-1", "--duplicate", "SCP-2", "--related", "SCP-3"],
  ["obj", "link", "SCP-1", "--related", "SCP-2", "--title", "t"],
  ["obj", "unlink", "lnk_1"],
  ["obj", "unlink", "rel_1"],
  ["obj", "unlink", "SCP-1"],
  ["obj", "update", "SCP-2", "slipping", "--health", "at_risk"],
  ["obj", "update", "SCP-2", "x"],
  ["obj", "update", "SCP-2", "x", "--health", "great"],
  ["obj", "watch"],
  ["obj", "watch", "local/scp"],
  ["obj", "watch", "scp"],
  ["obj", "watch", "SCP-3"],
  ["obj", "watch", "local/scp/core"],
  ["obj", "sub", "SCP-3", "--off"],
  ["obj", "sub", "acme/scp"],
  ["obj", "inbox"],
  ["obj", "inbox", "--unread", "--limit", "5"],
  ["obj", "inbox", "--read", "ntf_1,,ntf_2"],
  ["obj", "inbox", "--read", "ntf_1", "--read-all"],
  ["obj", "inbox", "--read-all"],
  ["obj", "frobnicate"],
  ["space"],
  ["space", "ls", "--all"],
  ["space", "show", "local/scp"],
  ["space", "new", "scp", "SCP", "--name", "SCP", "--access", "org_read", "--timezone", "Europe/Berlin", "--body", "d", "--org"],
  ["space", "new", "Scp", "SCP"],
  ["space", "new", "scp", "Scp"],
  ["space", "new", "scp", "ABCDEFGHIJK"],
  ["space", "new", "scp", "SCP", "--access", "public"],
  ["space", "set", "local/scp", "--archived"],
  ["space", "set", "local/scp"],
  ["space", "member", "local/scp", "local/w"],
  ["space", "member", "local/scp", "local/w", "--rm"],
  ["space", "member", "local/scp", "local/w", "--rm", "--tree"],
  ["space", "member", "local/scp", "local/w", "--role", "owner"],
  ["initiative", "ls", "status:in_progress", "--space", "local/scp"],
  ["initiative", "new", "Rust port", "--space", "local/scp", "--target", "2027-01-31", "--status", "in_progress"],
  ["initiative", "new", "Rust port"],
  ["initiative", "show", "SCP-1"],
  ["initiative", "set", "SCP-1", "--prio", "urgent"],
  ["initiative", "set", "SCP-1"],
  ["initiative", "link", "SCP-1", "SCP-4"],
  ["initiative", "link", "SCP-1", "SCP-4", "--rm"],
  ["initiative", "new", "x", "--space", "s", "--state", "todo"],
  ["cycle", "ls", "local/scp"],
  ["cycle", "ls"],
  ["cycle", "new", "local/scp", "2026-12-14", "2026-12-27"],
  ["cycle", "new", "local/scp", "2026-12-14", "soon"],
  ["cycle", "add", "SCP-9", "current"],
  ["cycle", "add", "SCP-9", "none"],
  ["cycle", "show", "cyc_1"],
  ["obj", "set", "SCP-1", "--cycle", "next"],
  ["obj", "show", "SCP-1", "--links"],
  ["obj", "wake", "SCP-7"],
  ["obj", "wake", "SCP-7", "the review asked for a test", "--fresh"],
  ["obj", "wake"],
  ["obj", "wake", "SCP-7", "a", "b"],
  ["obj", "new", "x", "--space", "s", "--fresh"],
];

/** calls that read before they send: the scripted answers each read gets, in order */
const OBJ_RESOLVE_CASES: { argv: string[]; answers: unknown[] }[] = [
  { argv: ["initiative", "link", "SCP-1", "SCP-4"], answers: [{ id: "obj_p", initiatives: ["obj_x"], version: 7 }, { id: "obj_i" }] },
  { argv: ["initiative", "link", "SCP-1", "SCP-4", "--rm"], answers: [{ id: "obj_p", initiatives: ["obj_x", "obj_i"], version: 2 }, { id: "obj_i" }] },
  { argv: ["initiative", "link", "SCP-1", "SCP-4"], answers: [{ id: "obj_p" }, {}] },
  { argv: ["obj", "close", "SCP-2"], answers: [{ kind: "project" }] },
  { argv: ["obj", "close", "SCP-2", "--canceled", "--comment", "dropped"], answers: [{ kind: "initiative" }] },
  { argv: ["obj", "close", "SCP-3"], answers: [{ kind: "issue" }] },
  {
    argv: ["cycle", "add", "SCP-9", "current"],
    answers: [
      { space: "local/scp" },
      {
        records: [
          { id: "cyc_1", status: "past" },
          { id: "cyc_2", status: "current" },
        ],
      },
    ],
  },
  {
    argv: ["obj", "set", "SCP-9", "--cycle", "next"],
    answers: [
      { space: "local/scp" },
      {
        records: [
          { id: "cyc_4", status: "upcoming", starts_on: "2027-01-11" },
          { id: "cyc_3", status: "upcoming", starts_on: "2026-12-28" },
        ],
      },
    ],
  },
  { argv: ["obj", "new", "x", "--space", "local/scp", "--cycle", "current"], answers: [{ records: [{ id: "cyc_2", status: "current" }] }] },
  { argv: ["obj", "new", "x", "--parent", "SCP-1", "--cycle", "next"], answers: [{ space: "local/scp" }, { records: [] }] },
  {
    argv: ["cycle", "add", "SCP-9", "current"],
    answers: [
      { space: "local/scp" },
      { records: [{ id: "cyc_1", status: "past" }], cursor: "p2" },
      { records: [{ id: "cyc_2", status: "current" }], cursor: "p3" },
    ],
  },
  {
    argv: ["cycle", "add", "SCP-9", "next"],
    answers: [
      { space: "local/scp" },
      { records: [{ id: "cyc_5", status: "upcoming", starts_on: "2027-02-01" }], cursor: "p2" },
      { records: [{ id: "cyc_4", status: "upcoming", starts_on: "2027-01-18" }], cursor: null },
    ],
  },
];

/** what a spawn's grant asks for and what its hand-back writes, for the native spawn */
function objFleetGoldens() {
  const objectives = [
    { values: {}, prompt: "fix the parser\nthen test", kind: "issue", env: {} },
    { values: {}, prompt: "   ", kind: "issue", env: {} },
    { values: {}, prompt: `use ghp_${"A1b2C3d4".repeat(5)} to push`, kind: "issue", env: {} },
    { values: {}, kind: "project", env: {} },
    { values: { obj: "SCP-4" }, prompt: "p", kind: "issue", env: {} },
    { values: { obj: "SCP-4", "obj-kind": "project" }, prompt: "p", kind: "issue", env: {} },
    { values: { obj: "SCP-4", "obj-kind": "assign" }, prompt: "p", kind: "issue", env: {} },
    { values: { "obj-kind": "assign" }, kind: "issue", env: {} },
    { values: { "obj-kind": "epic" }, kind: "issue", env: {} },
    { values: { obj: "" }, kind: "issue", env: {} },
    { values: { "no-obj": true }, kind: "issue", env: {} },
    { values: { "no-obj": true, obj: "SCP-1" }, kind: "issue", env: {} },
    { values: {}, prompt: "p", kind: "issue", env: { SCP_OBJECTIVES_FLEET: "0" } },
    { values: { "no-obj": true }, kind: "issue", env: { SCP_OBJECTIVES_FLEET: "0" } },
  ].map((input) => {
    try {
      return { input, objective: spawnObjective(input.values as Values, input.prompt, input.kind as "issue" | "project", input.env) ?? null };
    } catch (error) {
      if (!(error instanceof RelayUsage)) throw error;
      return { input, error: error.message };
    }
  });
  const output = [
    "opened https://github.com/acme/scp/pull/412 and https://github.com/acme/scp/pull/412.",
    "commit https://github.com/acme/scp/commit/abcdef0123456789abcdef0123456789abcdef0123 and https://github.com/acme/scp/commit/abc12",
    "released https://github.com/acme/scp/releases/tag/v1.2.0-rc.1+b, see https://github.com/acme/scp/issues/9",
    "https://github.com//x/pull/1 https://github.com/a/b/pull/ https://github.com/a.b/c_d-e/pull/77)",
  ].join("\n");
  const links = [output, "", Array.from({ length: 20 }, (_, n) => `https://github.com/a/b/pull/${n}`).join(" ")].map((text) => ({
    text,
    links: handbackLinks(text),
  }));
  const worker = { id: "ep_w", address: "local/worker" };
  const handbacks = [
    { item: { id: "obj_1", kind: "issue", state_category: "started" }, code: 0, output },
    { item: { id: "obj_1", kind: "issue", state_category: "started" }, code: 3, output: "tests failed" },
    { item: { id: "obj_1", kind: "issue" }, code: 0, output: "did a thing\n\n  BLOCKED: need the token  \n\n" },
    { item: { id: "obj_1", kind: "issue" }, code: 0, output: "blockedness is fine" },
    { item: { id: "obj_1", kind: "issue", state_category: "completed" }, code: 0, output: "" },
    { item: { id: "obj_2", kind: "project", state_category: "started" }, code: 0, output: "lane done\nall merged" },
    { item: { id: "obj_2", kind: "project" }, code: 1, output: "" },
    { item: { id: "obj_2", kind: "project", state_category: "canceled" }, code: 1, output: "x" },
  ].map((input) => ({ input, ops: handbackOps(input.item, worker, input.code, input.output) }));
  return { objectives, links, worker, handbacks };
}

/** PR metas from gh's fields, and the signal between two of them */
function prGoldens() {
  const base: GhPr = {
    number: 7,
    state: "OPEN",
    isDraft: false,
    reviewDecision: "REVIEW_REQUIRED",
    statusCheckRollup: [{ status: "COMPLETED", conclusion: "SUCCESS" }],
    comments: [],
    reviews: [],
    headRefOid: "abc1234",
    updatedAt: "2026-12-09T10:00:00Z",
  };
  const prs: GhPr[] = [
    base,
    { ...base, isDraft: true, statusCheckRollup: [{ status: "IN_PROGRESS", conclusion: null }] },
    { ...base, state: "MERGED", statusCheckRollup: [{ state: "FAILURE" }, { conclusion: "SUCCESS" }] },
    { state: "CLOSED", statusCheckRollup: null },
    { ...base, statusCheckRollup: [{ status: "COMPLETED", conclusion: null }, { state: "pending" }] },
    { ...base, statusCheckRollup: [], reviewDecision: "APPROVED", comments: [{}], reviews: [{}, {}] },
    { ...base, reviewDecision: "CHANGES_REQUESTED", headRefOid: "def5678" },
    { ...base, statusCheckRollup: [{ conclusion: "TIMED_OUT" }], headRefOid: "def5678" },
    { number: 3, state: "weird", reviewDecision: null },
  ];
  const metas = prs.map((pr) => ({ pr, meta: prMeta(pr) }));
  const signals = [];
  for (const old of [undefined, ...metas.map((m) => m.meta)])
    for (const { meta } of metas) signals.push({ old: old ?? null, now: meta, signal: prSignal(old, meta) ?? null });
  return { metas, signals };
}

/** the importer's plan for the fixture ledger and roster, and what three runs of it ask and get from an objectives home */
async function importGoldens() {
  const fixtures = join(root, "packages/cli/src/testing/fixtures");
  const ledger = { text: readFileSync(join(fixtures, "ledger.md"), "utf8"), source: "ledger.md" };
  const roster = { text: readFileSync(join(fixtures, "roster.md"), "utf8"), source: "roster.md" };
  const opts = { space: "local/platform", rosterSpace: "local/scp", repos: { platform: "example/platform", scp: "example/scp" } };
  const plan = planImport(ledger, roster, opts);
  const home = new ObjMock();
  const runs = [];
  const edited = {
    ...ledger,
    text: ledger.text.replace("the TypeScript and Python SDKs are out", "both SDKs are out").replace("💡 **Revenue page**", "🛠 **Revenue page**"),
  };
  const fixed = { ...roster, text: roster.text.replace("BROKEN confirmed; fix PR #307", "running; fix PR #307") };
  const relinked = { ...opts, repos: { ...opts.repos, scp: "example/scp2" } };
  for (const [name, source] of [
    ["first", ledger],
    ["again", ledger],
    ["edited", edited],
    ["relinked", ledger],
  ] as const) {
    if (name === "edited") {
      const shipped = home.items.find((row) => row.title === "SDKs shipped");
      if (shipped) shipped.title = "SDKs shipped, renamed by a person";
    }
    const transcript: { method: string; params: unknown; answer?: unknown; error?: { code: string; message: string } }[] = [];
    let n = 0;
    const report = await applyImport(
      planImport(source, name === "edited" ? undefined : name === "relinked" ? fixed : roster, name === "relinked" ? relinked : opts),
      new ObjectivesClient(async (method, params) => {
        const asked = structuredClone(params);
        try {
          const answer = await home.ask(method, params);
          transcript.push({ method, params: asked, answer: structuredClone(answer) });
          return answer;
        } catch (error) {
          const failed = error as Error & { code: string };
          transcript.push({ method, params: asked, error: { code: failed.code, message: failed.message } });
          throw error;
        }
      }),
      () => `c${++n}`,
      200,
    );
    runs.push({
      name,
      ledger: source === ledger ? "ledger" : "edited",
      roster: name === "edited" ? null : name === "relinked" ? "fixed" : "roster",
      transcript,
      report,
    });
  }
  return { opts, relinked, plan: plan.items, skipped: plan.skipped, lines: planLines(plan), edited: edited.text, fixed: fixed.text, runs };
}

async function objGoldens(): Promise<string> {
  const calls = OBJ_CASES.map((argv) => {
    const [verb, ...rest] = hoistIdentity(argv);
    let n = 0;
    try {
      const { values, positionals } = parseArgs({ args: rest, options: { ...OPTIONS, ...VERB_OPTIONS[verb!] }, allowPositionals: true, strict: true });
      return { argv, call: objCall(verb as ObjVerb, values as Values, positionals, () => `c${++n}`) };
    } catch (error) {
      if (!(error instanceof RelayUsage)) throw error;
      return { argv, error: error.message };
    }
  });
  const resolves: unknown[] = [];
  for (const { argv, answers } of OBJ_RESOLVE_CASES) {
    const [verb, ...rest] = hoistIdentity(argv);
    const { values, positionals } = parseArgs({ args: rest, options: { ...OPTIONS, ...VERB_OPTIONS[verb!] }, allowPositionals: true, strict: true });
    let n = 0;
    const call = objCall(verb as ObjVerb, values as Values, positionals, () => `c${++n}`);
    const asks: unknown[] = [];
    let at = 0;
    try {
      await resolveObjCall(
        call,
        new ObjectivesClient(async (method, params) => {
          asks.push([method, structuredClone(params)]);
          return answers[at++];
        }),
      );
      resolves.push({ argv, answers, asks, call });
    } catch (error) {
      if (!(error instanceof RelayUsage)) throw error;
      resolves.push({ argv, answers, asks, error: error.message });
    }
  }
  const principals = { ep_1: { address: "local/worker", name: "worker" }, ep_2: { address: null, name: "gone" } };
  const results: [string, unknown][] = [
    ["obj_items", { items: [], cursor: null }],
    [
      "obj_items",
      {
        items: [
          { short_id: "SCP-1", kind: "issue", state: "todo", priority: 2, title: "a", agent: "ep_1" },
          { short_id: "SCP-2", kind: "project", status: "in_progress", priority: 0, title: "b", agent: "ep_2" },
          { short_id: "SCP-3", kind: "issue", state: "done", title: "c", agent: null },
          { kind: "initiative", priority: 7, agent: "ep_9" },
        ],
        cursor: "k1",
        principals,
      },
    ],
    [
      "obj_get",
      {
        short_id: "SCP-1",
        kind: "issue",
        state: "in_review",
        priority: 1,
        title: "a",
        agent: "ep_1",
        owner: "ep_2",
        address: "local/scp/SCP-1",
        body: "brief\nline 2",
        principals,
      },
    ],
    ["obj_get", { short_id: "SCP-1", kind: "issue", state: "todo", title: "a", owner: null, body: "" }],
    [
      "obj_get",
      {
        id: "obj_1",
        short_id: "SCP-1",
        kind: "project",
        status: "in_progress",
        title: "p",
        owner: "ep_2",
        principals,
        children: [{ short_id: "SCP-5", kind: "issue", state: "todo", title: "kid", agent: "ep_1" }],
        comments: { comments: [{ id: "cmt_1", author: "ep_1", created_at: "t1", body: "first\nsecond" }], cursor: null },
        links: { items: [{ id: "lnk_1", kind: "pr", url: "https://github.com/a/b/pull/7", title: "" }], cursor: "x" },
        relations: [
          { id: "rel_1", relation: "blocks", from: "obj_1", to: "obj_2", from_short_id: "SCP-1", to_short_id: "SCP-2" },
          { id: "rel_2", relation: "blocked_by", from: "obj_3", to: "obj_1", from_short_id: "SCP-3", to_short_id: "SCP-1" },
        ],
        updates: { records: [] },
        events: [{ at: "t2", type: "state", summary: "todo -> in_progress" }, { type: "created" }],
      },
    ],
    ["obj_create", { short_id: "SCP-4", kind: "issue", state: "backlog", priority: 4, title: "new" }],
    ["obj_spaces", { spaces: [] }],
    [
      "obj_spaces",
      {
        spaces: [
          { key: "SCP", address: "local/scp", name: "SCP", counts: { open: 3, items: 9 } },
          { key: "KY", address: "acme/ky" },
        ],
      },
    ],
    ["obj_space_create", { key: "SCP", address: "local/scp" }],
    ["obj_release", { moved: 2 }],
    ["obj_release", {}],
    [
      "obj_inbox",
      {
        unread: 1,
        notifications: [
          { id: "ntf_1", item: { short_id: "SCP-1" }, reason: "assigned", summary: "you are the agent", read_at: null },
          { id: "ntf_2", reason: "mention", read_at: "t" },
        ],
      },
    ],
    ["obj_inbox_mark", { updated: 3 }],
    ["obj_watch", { watching: ["local/scp", "local/ky"] }],
    ["obj_watch", { watching: [] }],
    ["obj_subscribe", { subscribed: true }],
    ["obj_subscribe", { subscribed: false }],
    ["obj_rm", { removed: true }],
    ["obj_records", { records: [] }],
    ["obj_records", { records: [{ id: "cyc_1", name: null, starts_on: "2026-12-14", ends_on: "2026-12-27", status: "current" }] }],
    ["obj_put", { id: "cmt_1" }],
    ["obj_put", {}],
    ["obj_batch", { results: [{}, {}] }],
    ["obj_wake", { outcome: "waking", target: "ep_1", principals }],
    ["obj_wake", { outcome: "fresh", target: null }],
    ["obj_unknown", { a: 1 }],
  ];
  const lines = results.map(([method, result]) => ({ method, result, lines: objLines(method, result) }));
  const events = [
    { space: "local/scp", seq: 4, event: { at: "2026-12-09T10:00:00Z", type: "state", item: "obj_1", summary: "todo -> done" }, item: { short_id: "SCP-1" } },
    { space: "local/scp", seq: 5, event: { at: "2026-12-09T10:01:00Z", type: "space", item: null, summary: "" } },
    {},
  ].map((params) => ({ params, line: objEventLine(params) }));
  const contexts = [
    {},
    { item: null, question: null, last_update: null, prs: [], activity: [] },
    {
      item: {
        short_id: "SCP-7",
        title: "pick a token",
        kind: "issue",
        state: "blocked",
        address: "local/scp/SCP-7",
        owner: "ep_2",
        agent: "ep_1",
        body: "  brief\n",
      },
      reason: "blocked",
      question: { text: "which token?", kind: "question", by: "ep_1" },
      last_update: { kind: "handback", text: "blocked: no token", by: "ep_1", at: "2026-12-09T10:00:00Z" },
      prs: [
        { url: "https://github.com/a/b/pull/9", meta: { state: "open", checks: "fail", review: "pending" } },
        { url: "https://github.com/a/b/pull/10", meta: {} },
        { url: "https://github.com/a/b/pull/11", meta: null },
        {},
      ],
      activity: [
        { at: "2026-12-09T10:01:00Z", type: "woke", actor: "ep_2", summary: "woke the lane" },
        { type: "state", summary: "" },
        { at: "", actor: "ep_9" },
      ],
      principals,
    },
    {
      item: { short_id: "SCP-8", title: "lane", kind: "project", status: "paused", body: "   " },
      question: { text: "x", by: null },
      last_update: { text: "é".repeat(2100), at: null },
      prs: Array.from({ length: 20 }, (_, i) => ({ url: `https://github.com/a/b/pull/${i}` })),
      activity: Array.from({ length: 12 }, (_, i) => ({ type: `t${i}` })),
    },
    { item: { short_id: "SCP-9", kind: "issue", state: null, title: 5, body: `${"a".repeat(4095)}é tail` }, reason: "" },
  ].map((context) => ({ context, text: objContextText(context) }));
  return `${JSON.stringify({ calls, resolves, lines, events, contexts, fleet: objFleetGoldens(), import: await importGoldens(), prs: prGoldens() }, null, 2)}\n`;
}

const check = process.argv.includes("--check");
let drifted = false;
for (const [file, text] of [
  [OPTIONS_FILE, tables()],
  [PARSE_FILE, goldens()],
  [FLEET_FILE, await fleetGoldens()],
  [CLAUDE_BG_FILE, claudeBgGoldens()],
  [SCOPE_FILE, scopeGoldens()],
  [OBJ_FILE, await objGoldens()],
] as const) {
  if (!check) writeFileSync(file, text);
  else if (readFileSync(file, "utf8") !== text) {
    console.error(`${file} drifted from the TypeScript CLI: run bun scripts/cli-goldens.ts`);
    drifted = true;
  }
}
if (drifted) process.exit(1);
