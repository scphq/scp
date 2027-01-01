import { expect } from "bun:test";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { startFakeHubServer } from "@scp-dev/broker/testing";
import { PEEK, type PeekDigest, readText } from "@scp-dev/core";
import { chatInput } from "../../../cli/src/obj-chat";
import { startReferenceProvider } from "../objectives/reference-provider";
import { waitFor } from "../targets";
import { type BrokerFixture, brokerSuite, type Start, test } from "./suite";
import { cli } from "./target";

type Item = {
  id: string;
  short_id: string;
  state: string | null;
  status: string | null;
  agent: string | null;
  last_agent: string | null;
  parent: string | null;
};
type Page<T> = { records: T[] };

/** runs the CLI against the fixture's broker, as the harness-free shell of `env` */
function swarm(broker: BrokerFixture, args: string[], env: Record<string, string> = {}) {
  const run = Bun.spawnSync([process.execPath, "--no-env-file", cli, ...args], {
    env: { ...broker.target.env, ...env } as Record<string, string>,
    stdin: "ignore",
    stdout: "pipe",
    stderr: "pipe",
    timeout: 60_000,
  });
  return { code: run.exitCode, stdout: run.stdout.toString(), stderr: run.stderr.toString() };
}

/** a directory of stand-in harness programs, put first on the broker's PATH */
function bin(programs: Record<string, string>): string {
  const dir = mkdtempSync(join(tmpdir(), "scp-obj-bin-"));
  for (const [name, text] of Object.entries(programs)) {
    writeFileSync(join(dir, name), text);
    chmodSync(join(dir, name), 0o755);
  }
  return dir;
}

/** the human with a space `scp` whose tree member is `lead`, and a project the lead works on */
async function lane(broker: BrokerFixture) {
  const human = await broker.human();
  expect(swarm(broker, ["--as", "lead", "whoami"]).code).toBe(0);
  await human.request("obj_space_create", { slug: "scp", key: "SCP" });
  await human.request("obj_space_member", { space: "scp", principal: "local/lead", role: "member", tree: true });
  const project = await human.request<Item>("obj_create", { space: "scp", kind: "project", title: "lane", agent: "local/lead" });
  return { human, project };
}

/** an agent placed under the lead with a grant the lead's CLI issued, so the lead has authority over it */
async function child(broker: BrokerFixture, handle: string, harness: string, pid: number, claim: Record<string, unknown> = {}) {
  const issued = swarm(broker, ["--as", "lead", "spawn-env", "--name", handle]);
  const grant = /^SCP_GRANT=(\S+)$/m.exec(issued.stdout)?.[1];
  if (!grant) throw new Error(`spawn-env gave no grant: ${issued.stderr}`);
  const key = `pid:${pid}:conformance`;
  return broker.agent(handle, harness, {}, { grant, process: key, session: key, lineage: [key], ...claim });
}

type Chat = { id: string; item: string; state: string; mode?: string; endpoint?: string };
type Said = { messages: { from: string; text: string }[] };

function alive(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return true;
  } catch {
    return false;
  }
}

/** a ready side chat on a codex agent's item; its stand-in codex answers from the seeded context and records the launcher's pid */
async function sideChat(start: Start, session?: string) {
  const dir = mkdtempSync(join(tmpdir(), "scp-obj-chat-"));
  const programs = bin({
    codex: `#!/bin/sh
if [ "$1" = --version ]; then echo "codex-cli 0.177.1"; exit; fi
for arg do if [ "$arg" = mcp ]; then echo '[]'; exit; fi; done
echo $PPID > ${dir}/launcher
echo run >> ${dir}/runs
printf '%s\\0' "$1" >> ${dir}/argv
shift
while [ "$1" = "-c" ] || [ "$1" = "--disable" ] || [ "$1" = "--ignore-rules" ]; do
  if [ "$1" = "--ignore-rules" ]; then shift; else shift 2; fi
done
printf '%s\\0' "$@" >> ${dir}/argv
${session ? `printf '%s\\n' 'OpenAI Codex' '--------' 'session id: ${session}' '--------' >&2` : ""}
for prompt do :; done
case "$prompt" in *"Person: and then?") echo "then nothing";; *"pick a token"*"which one?"*) echo "the vault token, from the context";; *) echo "no context";; esac
`,
  });
  const broker = await start({ env: { PATH: `${programs}:${process.env.PATH}` } });
  const { human, project } = await lane(broker);
  const key = "pid:500:conformance";
  const agent = await broker.agent("cx", "codex", {}, { process: key, session: key, lineage: [key] });
  await agent.request("event", { kind: "tool", session_id: "cx-session" });
  await human.request("obj_space_member", { space: "scp", principal: "local/cx", role: "member" });
  const issue = await human.request<Item>("obj_create", { parent: project.id, kind: "issue", title: "pick a token", agent: "local/cx" });
  const chat = await human.request<Chat>("obj_chat_start", { item: issue.id });
  expect(chat.mode).toBe("seeded");
  await waitFor(
    async () => (await human.request<{ chats: Chat[] }>("obj_chats", { item: issue.id })).chats.some((c) => c.id === chat.id && c.state === "ready"),
    "the launcher's ready",
    15_000,
  );
  /** the launcher's pid, learned from a first turn of the stand-in harness */
  const launcher = async () => {
    if (!existsSync(join(dir, "launcher"))) {
      await human.request("obj_chat_send", { chat: chat.id, text: "who runs you?" });
      await waitFor(() => existsSync(join(dir, "launcher")), "a turn of the harness", 15_000);
    }
    return Number(readFileSync(join(dir, "launcher"), "utf8"));
  };
  /** how many harness turns the launcher ran */
  const runs = () => (existsSync(join(dir, "runs")) ? readFileSync(join(dir, "runs"), "utf8").split("\n").filter(Boolean).length : 0);
  const argv = () => readFileSync(join(dir, "argv"), "utf8").split("\0").slice(0, -1);
  return { broker, human, chat, launcher, runs, argv, programs: [dir, programs] };
}

brokerSuite("broker objectives fleet", (start) => {
  for (const origin of ["local", "provider", "hub"] as const) {
    test(`a seeded ${origin} chat gives the launcher exactly the peek turns through the item event`, async () => {
      const provider = origin === "provider" ? startReferenceProvider({ secret: crypto.randomUUID() }) : undefined;
      const hub = origin === "hub" ? startFakeHubServer({ tokens: { t: { tokenId: "tok", user: "ada" } } }) : undefined;
      try {
        const broker = await start({
          env: {
            SCP_TEST_HOOKS: "1",
            SCP_TEST_OBJ_CHAT_COMMAND: JSON.stringify(["sh", "-c", 'cat > "$SCP_DIR/chat.tmp" && mv "$SCP_DIR/chat.tmp" "$SCP_DIR/chat.in"']),
            ...(origin === "local" ? {} : { SCP_OBJ_CHAT_REMOTE_PEEK: "1" }),
            ...(provider ? { SCP_OBJECTIVES_URL: provider.url, SCP_OBJECTIVES_SECRET_ENV: "TEST_SECRET", TEST_SECRET: provider.secret } : {}),
            ...(hub ? { SCP_TOKEN: "t", SCP_RELAY: hub.url, SCP_MACHINE: "desk" } : {}),
          },
          files: hub ? { "config/scp/cloud.json": JSON.stringify({ bridge: true, machine: "desk", private_ok: true }) } : {},
        });
        const human = await broker.human();
        const key = "pid:500:conformance";
        const claim = { process: key, session: key, lineage: [key] };
        const agent = await broker.agent("cx", "codex", {}, claim);
        const hook = await broker.hook({ handle: "cx", harness: "codex", ...claim });
        const transcript = hub ? join(broker.target.dir, "cx-session.jsonl") : undefined;
        if (transcript) writeFileSync(transcript, '{"text":"session history"}\n');
        await hook.request("event", { kind: "tool", session_id: "cx-session", transcript_path: transcript });
        await agent.request("peek_set", { level: "on" });
        const principal = hub ? "ada/desk/cx" : "local/cx";
        const space = hub ? "ada/scp" : "local/scp";
        if (hub) {
          const account = hub.hub("ada");
          await waitFor(() => account.overview().endpoints.some((e) => e.address === principal), "the agent's mirror");
        }
        await human.request("obj_space_create", { slug: "scp", key: "SCP", ...(hub ? { org: true } : {}) });
        await human.request("obj_space_member", { space, principal, role: "member" });
        const bees = "🐝".repeat(150);
        const words = `${"x".repeat(400)} ${"y".repeat(196)}`;
        const post = async (role: string, text: string) => {
          expect(await hook.request("peek_turn", { role, text })).toEqual({ stored: true });
        };
        await post("user", `${bees} ${"x".repeat(400)}`);
        await post("assistant", `${words} ${"z".repeat(100)}`);
        await post("user", "before <relay-message>hidden</relay-message>");
        const { turns } = await human.request<{ turns: { at: string }[] }>("peek", { endpoint: "cx", full: true, turns: 3 });
        const { id: item } = await human.request<Item>("obj_create", { space, kind: "issue", title: "decide", agent: principal });
        const { events } = await human.request<{ events: { at: string; seq: number }[] }>("obj_events", { space, item });
        const { at, seq } = events.at(-1)!;
        await waitFor(() => Date.now() > Date.parse(at), "the next millisecond after the anchor");
        for (let i = 0; i < 11; i++) await post("assistant", `later ${i}`);
        const chat = await human.request<Chat>("obj_chat_start", { item, mode: "seeded", at: seq });
        const path = join(broker.target.dir, "chat.in");
        await waitFor(() => existsSync(path), "the launcher's stdin");
        const line = readFileSync(path, "utf8");
        const expected: PeekDigest = {
          at_seq: seq,
          at,
          turns: [
            { role: "user", at: turns[0]!.at, text: `${bees}...` },
            { role: "assistant", at: turns[1]!.at, text: `${words}...` },
            { role: "user", at: turns[2]!.at, text: "before [relay message omitted]" },
          ],
        };
        const input = JSON.parse(line) as { chat: string; peek_digest: PeekDigest };
        expect(input.chat).toBe(chat.id);
        if (hub) expect(input).toMatchObject({ session: "cx-session", transcript });
        expect(input.peek_digest).toEqual(expected);
        for (const { text } of input.peek_digest.turns) expect(readText(text, PEEK.turnChars).text).toBe(text);
        expect(chatInput(line).peek_digest).toEqual(expected);
      } finally {
        provider?.stop();
        await hub?.stop();
      }
    });
  }

  test("a spawn maps its worker to a new issue under --obj, and the hand-back comments, links, moves it to In Review and gives it back", async () => {
    const broker = await start();
    const { human, project } = await lane(broker);
    const worker = `${JSON.stringify(process.execPath)} --no-env-file ${JSON.stringify(cli)} whoami >/dev/null 2>&1; echo "opened https://github.com/a/b/pull/9"`;
    const run = swarm(broker, ["--as", "lead", "spawn", "--fg", "--name", "w", "--obj", project.short_id, "--", "sh", "-c", worker]);
    expect(run.stderr).not.toContain("error");
    const { items } = await human.request<{ items: Item[] }>("obj_items", { space: "scp", filter: `parent:${project.short_id}` });
    expect(items).toHaveLength(1);
    const issue = await human.request<Item & { comments: Page<{ kind: string; body: string }>; links: Page<{ url: string; kind: string }> }>("obj_get", {
      item: items[0]!.id,
      include: ["comments", "links"],
    });
    expect(issue).toMatchObject({ state: "in_review", parent: project.id });
    expect(issue.agent).not.toBe(issue.last_agent);
    expect(issue.comments.records.map((c) => c.kind)).toEqual(["handback"]);
    expect(issue.comments.records[0]!.body).toContain("opened https://github.com/a/b/pull/9");
    expect(issue.links.records.map(({ url, kind }) => ({ url, kind }))).toEqual([{ url: "https://github.com/a/b/pull/9", kind: "pr" }]);
  });

  test("swarm obj wake revives the item's hibernated lane through its waker, on the item's thread", async () => {
    const home = mkdtempSync(join(tmpdir(), "scp-obj-wake-"));
    const broker = await start({
      files: {
        "config/scp/wakers.json": JSON.stringify({
          vm: { command: ["sh", "-c", `cat > /dev/null; printf %s "$SCP_WAKE_THREAD" > ${home}/thread`], timeout_s: 5 },
        }),
      },
    });
    const { human, project } = await lane(broker);
    const worker = await child(broker, "w", "codex", 300);
    const issue = await human.request<Item>("obj_create", { parent: project.id, kind: "issue", title: "fix it", agent: "local/w" });
    await worker.request("hibernate", { wake: "vm", ref: "box-1" });
    await worker.close();
    const woke = swarm(broker, ["--as", "lead", "obj", "wake", issue.short_id, "look at the review", "--json"]);
    expect(woke.stderr).toBe("");
    expect(woke.code).toBe(0);
    expect(JSON.parse(woke.stdout)).toMatchObject({ outcome: expect.stringMatching(/^(waking|queued)$/), target: worker.id });
    await waitFor(() => existsSync(join(home, "thread")), "the lane's waker", 10_000);
    expect(readFileSync(join(home, "thread"), "utf8")).toBe(`obj:${issue.id}`);
    rmSync(home, { recursive: true, force: true });
  });

  test("an ended --bg lane woken about its item resumes naming the item, without the item's text read for it", async () => {
    const session = "3f2a9c1e-7b4d-4e8f-9a01-23456789abcd";
    const calls = mkdtempSync(join(tmpdir(), "scp-obj-claude-"));
    const programs = bin({
      claude: `#!/bin/sh
if [ "$1" = "agents" ]; then echo "[]"; exit 0; fi
printf '%s\n' "$@" > ${calls}/argv
echo "backgrounded · 3f2a9c1e"
`,
    });
    const broker = await start({ env: { PATH: `${programs}:${process.env.PATH}` } });
    const { human, project } = await lane(broker);
    const bg = join(broker.target.dir, "claude-bg");
    mkdirSync(bg, { recursive: true, mode: 0o700 });
    writeFileSync(join(bg, "3f2a9c1e.state.json"), JSON.stringify({ sessionId: session, cwd: calls, name: "bg", handle: "bg" }));
    const bgLane = await child(broker, "bg", "claude-code", 400, { harness_session: session });
    const issue = await human.request<Item>("obj_create", { parent: project.id, kind: "issue", title: "pick a token", agent: "local/bg", body: "the brief" });
    await bgLane.request("obj_put", { type: "comment", kind: "handback", item: issue.id, body: "blocked: no token for the registry" });
    await bgLane.request("hibernate", { wake: "claude-bg", ref: session });
    await bgLane.close();
    expect(swarm(broker, ["--as", "lead", "obj", "wake", issue.short_id, "the token is in the vault"]).code).toBe(0);
    await waitFor(() => existsSync(join(calls, "argv")), "claude --bg --resume", 15_000);
    const argv = readFileSync(join(calls, "argv"), "utf8");
    expect(argv).toStartWith(`--bg\n--resume\n${session}\n`);
    expect(argv).toContain(`Its thread names objectives item ${issue.id}: read the item with the obj tool (action show).`);
    for (const part of ["blocked: no token for the registry", "the brief"]) expect(argv).not.toContain(part);
    rmSync(calls, { recursive: true, force: true });
    rmSync(programs, { recursive: true, force: true });
  });

  for (const session of [undefined, "3f2a9c1e-7b4d-4e8f-9a01-23456789abcd"]) {
    test(`a seeded side chat ${session ? "resumes its own Codex session after broker restart" : "rebuilds without a Codex header"} and exits when ended`, async () => {
      const { broker, human, chat, launcher, argv, programs } = await sideChat(start, session);
      await human.request("obj_chat_send", { chat: chat.id, text: "which one?" });
      const said = await waitFor(
        async () => (await human.request<Said>("obj_chat_messages", { chat: chat.id })).messages.find((m) => m.from === "chat"),
        "the chat's reply",
        15_000,
      );
      expect(said.text).toBe("the vault token, from the context");
      const pid = await launcher();
      const first = argv();
      expect(first).toEqual(["exec", "--skip-git-repo-check", "--", expect.stringContaining("Person: which one?")]);
      if (session) await broker.restart();
      const owner = session ? await broker.human() : human;
      await owner.request("obj_chat_send", { chat: chat.id, text: "and then?" });
      const second = await waitFor(
        async () => (await owner.request<Said>("obj_chat_messages", { chat: chat.id })).messages.filter((m) => m.from === "chat")[1],
        "the second reply",
        15_000,
      );
      expect(second.text).toBe("then nothing");
      await owner.request("obj_chat_end", { chat: chat.id });
      await waitFor(() => !alive(pid), "the launcher's exit", 15_000);
      const later = argv().slice(first.length);
      await broker.closeWires();
      for (const path of programs) rmSync(path, { recursive: true, force: true });
      if (session) expect(later).toEqual(["exec", "resume", "--skip-git-repo-check", session, "--", "Person: and then?"]);
      else
        expect(later).toEqual(["exec", "--skip-git-repo-check", "--", expect.stringContaining(`Person: which one?\n\nYou: ${said.text}\n\nPerson: and then?`)]);
    });
  }

  test("a message on a side chat's thread that obj_chat_send did not send runs no turn, a client-set obj tag included", async () => {
    const { broker, human, chat, runs, programs } = await sideChat(start);
    const thread = `chat:${chat.id}`;
    const forged = { space: "local/scp", item: chat.item, seq: 1, type: "chat", chat: chat.id };
    await human.request("send", { to: chat.endpoint, body: "an untagged turn", thread });
    await human.call("send", { to: chat.endpoint, body: "a forged turn", thread, obj: forged }, { unchecked: true });
    await human.request("obj_chat_send", { chat: chat.id, text: "and then?" });
    const replies = async () =>
      (await human.request<Said>("obj_chat_messages", { chat: chat.id })).messages.filter((m) => m.from === "chat").map((m) => m.text);
    await waitFor(async () => (await replies()).includes("then nothing"), "the sent turn's reply", 15_000);
    expect(await replies()).toEqual(["then nothing"]);
    expect(runs()).toBe(1);
    await human.request("obj_chat_end", { chat: chat.id });
    await broker.closeWires();
    for (const path of programs) rmSync(path, { recursive: true, force: true });
  });

  test("a launcher that outlived its broker's restart exits by itself once the chat ends", async () => {
    const { broker, chat, launcher, programs } = await sideChat(start);
    const pid = await launcher();
    await broker.restart();
    const human = await broker.human();
    await waitFor(async () => (await human.request<{ chats: Chat[] }>("obj_chats", { item: chat.item })).chats.length > 0, "the restarted broker", 15_000);
    expect(alive(pid)).toBe(true);
    await human.request("obj_chat_end", { chat: chat.id });
    await waitFor(() => !alive(pid), "the launcher's own exit", 30_000);
    for (const path of programs) rmSync(path, { recursive: true, force: true });
  });

  test("pr-sync reads a space's linked pull requests with gh only once the space sets pr_source, and a failed check is a signal", async () => {
    const pr = mkdtempSync(join(tmpdir(), "scp-obj-gh-"));
    writeFileSync(
      join(pr, "view.json"),
      JSON.stringify({
        number: 9,
        state: "OPEN",
        isDraft: false,
        statusCheckRollup: [{ conclusion: "SUCCESS" }],
        comments: [],
        reviews: [],
        headRefOid: "abc1234",
      }),
    );
    const programs = bin({ gh: `#!/bin/sh\ncat ${pr}/view.json\n` });
    const broker = await start();
    const { human, project } = await lane(broker);
    const issue = await human.request<Item>("obj_create", { parent: project.id, kind: "issue", title: "ship it", agent: "local/lead" });
    await human.request("obj_put", { type: "link", item: issue.id, url: "https://github.com/a/b/pull/9", kind: "pr" });
    const sync = () => swarm(broker, ["--as", "lead", "obj", "pr-sync", "scp", "--once", "--json"], { PATH: `${programs}:${process.env.PATH}` });
    const refused = sync();
    expect(refused.code).not.toBe(0);
    expect(refused.stderr).toContain("--pr-source gh");
    await human.request("obj_space_update", { space: "scp", set: { settings: { pr_source: "gh" } } });
    const first = sync();
    expect(first.stderr).toBe("");
    expect(JSON.parse(first.stdout)).toMatchObject({ checked: 1, written: 1, signals: [], failed: [] });
    writeFileSync(
      join(pr, "view.json"),
      JSON.stringify({
        number: 9,
        state: "OPEN",
        isDraft: false,
        statusCheckRollup: [{ conclusion: "FAILURE" }],
        comments: [],
        reviews: [],
        headRefOid: "abc1234",
      }),
    );
    expect(JSON.parse(sync().stdout)).toMatchObject({ written: 1, signals: [{ item: issue.id, signal: "check_failed" }] });
    const { records } = await human.request<Page<{ url: string; meta: { checks?: string } }>>("obj_records", { type: "link", item: issue.id });
    expect(records[0]!.meta.checks).toBe("fail");
    rmSync(pr, { recursive: true, force: true });
    rmSync(programs, { recursive: true, force: true });
  });
});
