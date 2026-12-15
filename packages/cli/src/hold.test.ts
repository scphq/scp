import { describe, expect, test } from "bun:test"
import { mkdtempSync, rmSync } from "node:fs"
import { createServer } from "node:net"
import { RelayClient, socketPath } from "@scp-dev/broker"
import { BROKER_STOPPING, type Envelope } from "@scp-dev/core"
import { RelayUsage } from "./common"
import { firstRun, framed, handBack, holdEndpoint, idleSeconds, parseHoldRef, refProblem, resumable, resumeBase, resumeSession, wokeBy } from "./hold"
import { durableCheck, harnessArgv, openingOutput } from "./spawn"

const uuid = () => "11111111-2222-3333-4444-555555555555"

async function install(first: string, fallback?: string) {
  const dir = mkdtempSync("/tmp/scp-hold-")
  const seen: [number, string, object][] = []
  let connections = 0
  const server = createServer((socket) => {
    const at = ++connections
    let buffer = ""
    socket.on("error", () => {})
    socket.on("data", (chunk) => {
      buffer += chunk
      for (let end = buffer.indexOf("\n"); end >= 0; end = buffer.indexOf("\n")) {
        const { id, method, params } = JSON.parse(buffer.slice(0, end))
        buffer = buffer.slice(end + 1)
        seen.push([at, method, params])
        const refuseRef = method === "wake" && params.ref && fallback
        const fail = at === 1 && method === "wake" && !refuseRef
        if (fail && first === "EOF") return socket.end()
        const endpoint = at === 1 && first === "no endpoint" ? null : { id: "worker" }
        const reply =
          fail || refuseRef
            ? { error: { code: -32000, message: refuseRef || first, data: { code: refuseRef || "unauthorized" } } }
            : { result: method === "hello" ? { endpoint, token: `token-${at}` } : { ok: true } }
        socket.write(`${JSON.stringify({ jsonrpc: "2.0", id, ...reply })}\n`)
      }
    })
  })
  const before = process.env.SCP_DIR
  const log: string[] = []
  try {
    await new Promise<void>((done, fail) => server.once("error", fail).listen(socketPath(dir), done))
    process.env.SCP_DIR = dir
    const held = await holdEndpoint(
      { handle: "w", harness: "codex", session: "env:one", grant: "g", exact: true },
      (endpoint) => (endpoint.id === "worker" ? "durable" : undefined),
      (line) => log.push(line),
    )
    try {
      const usable = await held?.client.request("whoami")
      return { seen, log, usable, token: held?.token, durable: held?.durable }
    } finally {
      held?.client.close()
    }
  } finally {
    if (before === undefined) delete process.env.SCP_DIR
    else process.env.SCP_DIR = before
    server.close()
    rmSync(dir, { recursive: true, force: true })
  }
}

describe("installing the initial spawn hold", () => {
  for (const first of [BROKER_STOPPING, "EOF"]) {
    test(`reclaims the same session and keeps the durable wake after ${first}`, async () => {
      const result = await install(first)
      expect(result).toMatchObject({ log: [], usable: { ok: true }, token: "token-2", durable: "durable" })
      const hello = result.seen[0]![2]
      const wake = { via: "spawn-resume", ref: "durable" }
      expect(result.seen).toEqual([
        [1, "hello", hello],
        [1, "wake", wake],
        [2, "hello", hello],
        [2, "wake", wake],
        [2, "whoami", {}],
      ])
    })
  }

  test("a denied wake fails without another connection or a plain wake", async () => {
    const { seen, log, usable } = await install("denied")
    expect(usable).toBeUndefined()
    expect(log).toEqual(["swarm spawn: w cannot be held for a resume: denied"])
    expect(seen.map(([, method]) => method)).toEqual(["hello", "wake"])
  })

  test("a claim with no endpoint fails before the durable ref is built, without reconnecting", async () => {
    const { seen, log, usable } = await install("no endpoint")
    expect(usable).toBeUndefined()
    expect(seen.map(([, method]) => method)).toEqual(["hello"])
    expect(log).toEqual(["swarm spawn: w cannot be held for a resume: the claim returned no endpoint"])
  })

  for (const code of ["unavailable", "invalid_params"]) {
    test(`a durable wake refused with ${code} falls back to a plain wake and logs once across a reconnect`, async () => {
      const { seen, log, usable, durable } = await install("EOF", code)
      expect(usable).toEqual({ ok: true })
      expect(durable).toBeUndefined()
      expect(log).toEqual([`swarm spawn: w is held, not durably: ${code}`])
      const wake = { via: "spawn-resume" }
      expect(seen.filter(([, method]) => method === "wake").map(([, , params]) => params)).toEqual([
        { ...wake, ref: "durable" },
        wake,
        { ...wake, ref: "durable" },
        wake,
      ])
    })
  }
})

describe("a held worker's resume", () => {
  test("each handback keeps its key on the spare connection if the first send loses its answer", async () => {
    const sent: { client_id: string }[] = []
    const connection = (closed: boolean) => {
      const client = new RelayClient()
      Object.defineProperty(client, "closed", { value: closed })
      client.request = (async (method: string, params: { client_id: string }) => {
        if (method === "send") sent.push(params)
        if (closed) throw new Error("lost answer")
      }) as RelayClient["request"]
      return client
    }
    for (let i = 0; i < 2; i++) await handBack(connection(true), connection(false), 0, { to: "local/parent", body: "done" })
    expect(sent).toHaveLength(4)
    expect(sent[0]).toMatchObject({ client_id: expect.any(String) })
    expect(sent[0]).toEqual(sent[1])
    expect(sent[2]).toEqual(sent[3])
    expect(sent[0]!.client_id).not.toBe(sent[2]!.client_id)
  })

  test("codex exec resumes as exec resume <session>, its prompt last; an ephemeral codex, a codex subcommand and claude do not", () => {
    expect(resumeBase(["codex", "exec", "-m", "o4", "-i", "shot.png", "do it"], "019a-s")).toEqual(["codex", "exec", "resume", "-m", "o4", "019a-s"])
    expect(resumeBase(["env", "A=1", "codex", "exec", "go"], "019a-s")).toEqual(["env", "A=1", "codex", "exec", "resume", "019a-s"])
    expect(resumeBase(["codex", "exec", "--ephemeral", "go"], "019a-s")).toBeUndefined()
    expect(resumeBase(["codex", "exec", "resume", "--last", "go"], "019a-s")).toBeUndefined()
    expect(resumeBase(["codex", "review", "go"], "019a-s")).toBeUndefined()
    expect(resumeBase(["claude", "-p", "go"], "019a-s")).toBeUndefined()
    expect(resumeBase(["codex", "exec", "go"], "bad session")).toBeUndefined()
    expect([resumable(["/opt/bin/codex", "exec", "go"]), resumable(["claude", "-p", "go"])]).toEqual(["codex", undefined])
  })

  test("codex exec with common flags or a prompt on stdin resumes with the flags resume takes, its own before resume", () => {
    const flags = ["-m", "gpt-x", "-c", "k=v", "--skip-git-repo-check", "--json", "-C", "/w"]
    expect(resumeBase(["codex", "exec", ...flags, "go"], "019a-s")).toEqual([
      "codex",
      "exec",
      "-C",
      "/w",
      "resume",
      "-m",
      "gpt-x",
      "-c",
      "k=v",
      "--skip-git-repo-check",
      "--json",
      "019a-s",
    ])
    expect(resumeBase(["codex", "exec", "--skip-git-repo-check"], "019a-s")).toEqual(["codex", "exec", "resume", "--skip-git-repo-check", "019a-s"])
    expect(resumeBase(["codex", "exec", "-m", "gpt-x", "-"], "019a-s")).toEqual(["codex", "exec", "resume", "-m", "gpt-x", "019a-s"])
    expect(resumeBase(["codex", "-c", "k=v", "exec", "--", "-"], "019a-s")).toEqual(["codex", "-c", "k=v", "exec", "resume", "019a-s"])
  })

  test("agy resumes with --conversation <id> -p; grok with --resume <id> -p, its allow rules added at launch; neither when interactive", () => {
    expect(resumeBase(["agy", "-p", "hi", "--model", "m"], "conv-1")).toEqual(["agy", "--model", "m", "--conversation", "conv-1", "-p"])
    expect(resumeBase(["agy", "-i", "hi"], "conv-1")).toBeUndefined()
    expect(resumeBase(["agy", "--model", "m"], "conv-1")).toBeUndefined()
    expect(resumeBase(["grok", "-p", "hi", "-s", "old"], "sess-1")).toEqual(["grok", "--resume", "sess-1", "-p"])
    const resumed = harnessArgv([...resumeBase(["grok", "-p", "hi"], "sess-1")!, "message"], {})
    expect(resumed.slice(0, 5)).toEqual(["grok", "--resume", "sess-1", "-p", "message"])
    expect(resumed.slice(5)).toEqual(firstRun(["grok", "-p", "hi"], uuid).command.slice(5))
    expect(resumed[5]).toBe("--allow")
    expect(resumeBase(["grok", "-p", "hi", "--always-approve"], "sess-1")).toEqual(["grok", "--always-approve", "--resume", "sess-1", "-p"])
    expect(resumeBase(["grok", "-c"], "sess-1")).toBeUndefined()
    expect(resumeBase(["kimi", "--agent", "rev", "-p", "hi", "--auto"], "session_1")).toEqual(["kimi", "--auto", "-S", "session_1", "-p"])
    expect(resumeBase(["kimi", "--auto"], "session_1")).toBeUndefined()
    expect(resumeBase(["kimi", "--session=", "-p", "hi"], "session_1")).toBeUndefined()
    expect(resumeBase(["kimi", "-p", "hi", "-r", "--auto"], "session_1")).toBeUndefined()
    expect(resumeBase(["kimi", "-S", "old", "--agent", "rev", "-p", "hi"], "session_1")).toBeUndefined()
  })

  for (const flags of [["-w", "wt1"], ["-w=wt1"], ["--worktree", "wt1"], ["--worktree=wt1"]]) {
    test(`kimi ${flags.join(" ")} cannot be held even when a hook reports a session`, () => {
      const command = ["kimi", ...flags, "-p", "hi"]
      expect([resumeBase(command, "session_1"), resumeSession(command, "session_1")]).toEqual([undefined, undefined])
    })
  }

  test("a durable spawn refuses a kimi worktree before launch", () => {
    const command = ["env", "A=1", "/opt/bin/kimi", "--agent", "rev", "--worktree=wt1", "-p", "hi"]
    expect(() => durableCheck({ durable: true }, command, "/work", 600)).toThrow("--durable: not resumable: with -w/--worktree")
  })

  test("only a kimi worktree adds the reason it cannot resume to the handback", () => {
    const reason = "not resumable: with -w/--worktree, Kimi runs its hooks in a different directory from the spawn runner"
    const command = ["kimi", "-w", "wt1", "-p", "hi"]
    expect(openingOutput(command, "done", "")).toEqual({ output: `done\n\n${reason}`, stderr: "" })
    expect(openingOutput(command, "", "warning")).toEqual({ output: "", stderr: `warning\n\n${reason}` })
    expect(openingOutput(["env", "A=1", "/bin/kimi", "--agent", "rev", "--worktree=wt1", "-p", "hi"], "", "").output).toBe(reason)
    expect(openingOutput(["kimi", "-p", "--worktree=wt1"], "done", "").output).toBe("done")
    expect(openingOutput(["kimi", "-p", "hi", "--", "-w", "wt1"], "done", "").output).toBe("done")
    expect(openingOutput(["sh", "-w", "wt1"], "done", "warning")).toEqual({ output: "done", stderr: "warning" })
  })

  test("a kimi prompt or an opening flag's value that looks like a worktree flag still resumes", () => {
    const command = ["kimi", "--agent", "-w", "-p", "--worktree=wt1"]
    expect(resumeBase(command, "session_1")).toEqual(["kimi", "-S", "session_1", "-p"])
    expect(resumeSession(command, "session_1")).toBe("session_1")
  })

  test("kimi with both a worktree and a session id cannot be held", () => {
    expect(resumeBase(["kimi", "-w", "wt1", "-S", "s9", "-p", "hi"], "session_1")).toBeUndefined()
  })

  test("muse exec resumes as exec --session-id <id>, without the first prompt's file, images and worktree; not without a session log", () => {
    expect(resumeBase(["muse", "--model", "m", "exec", "--yolo", "--image", "a.png", "-w", "create", "--prompt-file", "p.md"], "s-1")).toEqual([
      "muse",
      "--model",
      "m",
      "exec",
      "--yolo",
      "--session-id",
      "s-1",
    ])
    expect(resumeBase(["muse", "exec", "--session-id=old", "-c", "a=1", "--", "go"], "s-1")).toEqual(["muse", "exec", "-c", "a=1", "--session-id", "s-1"])
    for (const off of [["--no-session-log"], ["--api-key-stdin"]]) expect(resumeBase(["muse", "exec", ...off, "go"], "s-1")).toBeUndefined()
    expect(resumeBase(["muse", "resume", "--last"], "s-1")).toBeUndefined()
    expect(resumeBase(["muse", "exec", "go", "on"], "s-1")).toBeUndefined()
  })

  test("a muse exec's first run names a new session after exec unless it has one; one without a session log names none", () => {
    expect(firstRun(["muse", "--model", "m", "exec", "--json", "go"], uuid)).toEqual({
      command: ["muse", "--model", "m", "exec", "--session-id", uuid(), "--json", "go"],
      session: uuid(),
    })
    expect(firstRun(["muse", "exec", "--session-id", "mine", "go"], uuid)).toEqual({ command: ["muse", "exec", "--session-id", "mine", "go"], session: "mine" })
    expect(firstRun(["muse", "exec", "--no-session-log", "go"], uuid)).toEqual({ command: ["muse", "exec", "--no-session-log", "go"] })
    expect(firstRun(["muse", "--session-id", "top", "exec", "go"], uuid)).toEqual({ command: ["muse", "--session-id", "top", "exec", "go"], session: "top" })
    expect(firstRun(["muse", "exec", "-c", "--session-id", "go"], uuid)).toEqual({
      command: ["muse", "exec", "--session-id", uuid(), "-c", "--session-id", "go"],
      session: uuid(),
    })
    expect(firstRun(["muse", "exec", "-c", "--no-session-log", "go"], uuid).session).toBe(uuid())
    expect(resumeBase(["muse", "--session-id", "top", "exec", "go"], "top")).toEqual(["muse", "exec", "--session-id", "top"])
    expect(resumeBase(["muse", "exec", "-c", "--session-id", "go"], "s-1")).toEqual(["muse", "exec", "-c", "--session-id", "--session-id", "s-1"])
  })

  test("a grok's first run names a new session unless it has one; agy's session is its hook's, else its own --conversation", () => {
    const opened = firstRun(["grok", "-p", "hi"], uuid)
    expect(opened.session).toBe(uuid())
    expect(opened.command.slice(0, 5)).toEqual(["grok", "-p", "hi", "-s", uuid()])
    expect(firstRun(["grok", "-s", "mine", "-p", "hi"], uuid)).toMatchObject({ session: "mine", command: expect.not.arrayContaining([uuid()]) })
    expect(firstRun(["codex", "exec", "go"], uuid)).toEqual({ command: ["codex", "exec", "go"] })
    expect(resumeSession(["agy", "-p", "hi", "--conversation", "c-9"], undefined)).toBe("c-9")
    expect(resumeSession(["agy", "-p", "hi", "--conversation", "c-9"], "c-hook")).toBe("c-hook")
    expect(resumeSession(["kimi", "-p", "hi", "-S", "session_9"], undefined)).toBe("session_9")
    expect(resumeSession(["kimi", "-p", "hi"], "session_hook")).toBe("session_hook")
    expect(firstRun(["kimi", "-p", "hi"], uuid)).toEqual({ command: ["kimi", "-p", "hi"] })
    expect(resumeSession(["codex", "exec", "go"], null)).toBeUndefined()
  })

  test("a durable ref parses only as spawn wrote it, fits the wake ref cap and holds no credential", () => {
    const ref = { harness: "codex", session: "019a-s", cwd: "/w", argv: ["/bin/codex", "exec", "resume", "019a-s"], idle_s: 1800, parent: "local/lead" }
    expect(parseHoldRef(JSON.stringify(ref))).toEqual(ref as never)
    expect(parseHoldRef(JSON.stringify({ ...ref, idle_s: null }))?.idle_s).toBeNull()
    for (const bad of [
      { ...ref, harness: "muse" },
      { ...ref, argv: ["/bin/agy", "-p"] },
      { ...ref, cwd: "rel" },
      { ...ref, session: "a b" },
      { ...ref, idle_s: 0 },
      { ...ref, parent: "" },
    ])
      expect(parseHoldRef(JSON.stringify(bad))).toBeUndefined()
    expect(parseHoldRef("not json")).toBeUndefined()
    expect(refProblem(JSON.stringify(ref))).toBeUndefined()
    expect(refProblem("x".repeat(513))).toContain("over 512")
    expect(refProblem(JSON.stringify({ ...ref, argv: ["codex", "-c", "token=ghp_aB1cD2eF3gH4iJ5kL6mN7oP8qR9sT0uV1wX2y"] }))).toContain("credential")
    const grok = firstRun(["grok", "-p", "remember this"], uuid)
    const argv = ["/opt/homebrew/bin/grok", ...resumeBase(["grok", "-p", "remember this"], grok.session!)!.slice(1)]
    const held = { harness: "grok", session: grok.session, cwd: `/${"d".repeat(120)}`, argv, idle_s: 600, parent: `local/${"p".repeat(60)}` }
    expect(refProblem(JSON.stringify(held))).toBeUndefined()
    expect(parseHoldRef(JSON.stringify(held))).toEqual(held as never)
  })

  test("--idle takes seconds, a duration or Infinity, and 0 for no hold", () => {
    expect([idleSeconds("90"), idleSeconds("30m"), idleSeconds("Infinity"), idleSeconds("0")]).toEqual([90, 1800, Number.POSITIVE_INFINITY, 0])
    expect(() => idleSeconds("soon")).toThrow(RelayUsage)
  })

  test("a batch resumes as channel pushes joined by a blank line; the parent's newest message is the one it answers", () => {
    const message = (id: string, text: string, relation?: "parent") =>
      ({
        id,
        thread: "thr_x",
        reply_to: null,
        kind: "message",
        from: { address: relation ? "local/lead" : "local/peer", endpoint: "ep", user: "me", auth: "local-uid", claims: { harness: null, model: null } },
        to: "local/w",
        body: { text, mime: "text/plain" },
        data_class: "public",
        attachments: [],
        hop: 0,
        created_at: "2026-10-20T10:00:00.000Z",
        expires_at: "2026-10-27T10:00:00.000Z",
        ...(relation ? { relation } : {}),
      }) as Envelope
    const batch = [message("msg_1", "first", "parent"), message("msg_2", "second", "parent"), message("msg_3", "third")]
    const prompt = framed(batch)
    expect(prompt.split("<relay-message").length - 1).toBe(3)
    expect(prompt.indexOf("first")).toBeLessThan(prompt.indexOf("third"))
    expect(wokeBy(batch)).toBe("msg_2")
    expect(wokeBy([message("msg_3", "third")])).toBeUndefined()
  })
})
