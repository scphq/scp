import { Database } from "bun:sqlite"
import { describe, expect, test } from "bun:test"
import { agentCandidates, agentNotFoundMessage, agentTargetSegment, searchAgents, validateAgentQuery } from "./agent-search"
import { RelayCore, SendTargetMiss } from "./core"
import { type EndpointView, RelayError } from "./protocol"
import type { Sql, SqlValue } from "./sql"

function row(name: string, extra: Partial<EndpointView> = {}): EndpointView {
  return {
    id: name,
    address: name.includes("/") ? name : "local/" + name,
    kind: "agent",
    harness: "cli",
    cwd: null,
    model: null,
    labels: {},
    presence: "online",
    title: null,
    status: null,
    last_seen: null,
    ...extra,
  }
}

function matches(query: string, rows: EndpointView[]): string[] {
  return searchAgents(rows, validateAgentQuery(query)).endpoints.map((r) => r.id)
}

describe("agent search", () => {
  test("validation counts raw bytes and words before deduplication", () => {
    expect(validateAgentQuery(" word".repeat(16))).toEqual(["word"])
    expect(validateAgentQuery("😀".repeat(64))).toEqual(["😀".repeat(64)])
    expect(validateAgentQuery(" A\tb\nc\vd\fe\rf  a ")).toEqual(["a", "b", "c", "d", "e", "f"])
    expect(validateAgentQuery("\u00a0")).toEqual(["\u00a0"])
    for (const value of [undefined, null, false, 1, [], {}, "", "\t\r\n \v\f", "word ".repeat(17), " " + "é".repeat(128), "\ud800", "\udfff"]) {
      expect(() => validateAgentQuery(value)).toThrow(new RelayError("invalid_params", "query needs 1 to 16 words and at most 256 UTF-8 bytes"))
    }
  })

  test("exact handle, prefix, title, then other matches regardless of presence", () => {
    const rows = [row("xdoc"), row("a", { title: "Docs" }), row("docs", { presence: "idle" }), row("doc", { presence: "offline" })]
    expect(matches("DOC", rows)).toEqual(["doc", "docs", "a", "xdoc"])
    expect(matches("doc DOC", [row("x", { title: "Docs" }), row("docs"), row("doc")])).toEqual(["doc", "docs", "x"])
    const split = row("a", { title: "Docs", status: { state: "working", note: "index" } })
    expect(matches("docs  INDEX", [split, row("b", { title: "Index docs" })])).toEqual(["b", "a"])
    expect(matches("shell /SRC", [row("b", { cwd: "/src/index" }), row("z", { cwd: "/src/index", harness: "shell" })])).toEqual(["z"])
  })

  test("presence then rendered address and id in UTF-8 order", () => {
    const rows = [row("ui-c", { presence: "offline" }), row("ui-b", { presence: "hibernated" }), row("ui-a", { presence: "idle" }), row("ui-z")]
    expect(matches("ui", rows)).toEqual(["ui-z", "ui-a", "ui-b", "ui-c"])
    const machines = [row("team/desk/test"), row("local/test")]
    expect(matches("test", machines)).toEqual(["local/test", "team/desk/test"])
    expect(matches("DESK/te", machines)).toEqual(["team/desk/test"])
    const ids = ["\u{10000}", "\ue000", "a", "A"]
    expect(
      matches(
        "test",
        ids.map((id) => row("test", { id })),
      ),
    ).toEqual(ids.reverse())
  })

  test("only the six fields count, with literal separators and ASCII folding", () => {
    expect(matches("café", [row("a", { title: "CAFÉ" }), row("b", { title: "Café" }), row("c", { title: "Cafe\u0301" })])).toEqual(["b"])
    expect(matches("a\u00a0b", [row("a", { title: "a b" }), row("b", { title: "a\u00a0b" })])).toEqual(["b"])
    expect(matches("a-b", [row("a", { title: "a b" }), row("a-b")])).toEqual(["a-b"])
    const ignored = row("other", { title: "nee", cwd: "dle", model: "needle", labels: { note: "needle" }, parent: "needle", wake_on: "needle" })
    expect(matches("needle", [ignored])).toEqual([])
    expect(matches("human", [row("human", { kind: "human" }), row("z", { title: "human" })])).toEqual(["z", "human"])
  })

  test("counts every match while keeping ten, and probes only on an empty page", () => {
    const rows = Array.from({ length: 31 }, (_, i) => row("build" + String(i).padStart(2, "0")))
    for (const size of [10, 11, 31]) {
      const expected = { endpoints: rows.slice(0, 10), omitted: size - 10 }
      expect(searchAgents(rows.slice(0, size).reverse(), ["build"])).toEqual(expected)
      expect(searchAgents(rows.slice(0, size), ["build"])).toEqual(expected)
    }
    function* probe() {
      yield row("build")
      throw new Error("read past the first match")
    }
    const wider = probe()
    expect(searchAgents(rows, ["build"], wider).more_in_all).toBeUndefined()
    expect(searchAgents([], ["build"], wider)).toEqual({ endpoints: [], omitted: 0, more_in_all: true })
  })

  test("each search, including its wider probe, and each candidate lookup reads the clock once", () => {
    using db = new Database(":memory:")
    const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
    let reads = 0
    const core = new RelayCore(sql, { now: () => 1_800_000_000_000 + reads++, hash: (text) => new Bun.CryptoHasher("sha256").update(text).digest("hex") })
    core.migrate()
    const viewer = core.claim({ handle: "sender" }).endpoint.id
    core.claim({ handle: "indexer" })
    reads = 0
    expect(core.searchList("missing", { viewer }, false)).toEqual({ endpoints: [], omitted: 0 })
    expect(reads).toBe(1)
    expect(core.sendCandidates(viewer, "index", false, false)).toEqual([{ address: "local/indexer", title: null }])
    expect(reads).toBe(2)
  })

  test("widening retains outbound visibility and presence, even for an online hidden match", () => {
    using db = new Database(":memory:")
    const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
    let now = 1_800_000_000_000
    const core = new RelayCore(sql, { now: () => now, hash: (text) => new Bun.CryptoHasher("sha256").update(text).digest("hex"), historicAfterS: 60 })
    core.migrate()
    const old = core.claim({ handle: "api" }).endpoint.id
    core.disconnect(old)
    now += 61_000
    const viewer = core.claim({ handle: "sender" }).endpoint.id
    const hidden = core.claim({ handle: "api2" }).endpoint.id
    core.rulesSet({ kind: "endpoint", id: hidden, auth: "session" }, { in: [] })
    expect(core.searchList("api", { viewer }, false)).toEqual({ endpoints: [], omitted: 0, more_in_all: true })
    expect(core.searchList("api", { viewer, presence: "online" }, false)).toEqual({ endpoints: [], omitted: 0 })
    expect(core.searchList("api", { viewer, all: true }, false).endpoints.map((r) => r.address)).toEqual(["local/api"])
    expect(core.searchList("api", { viewer, historic: true }, false).endpoints.map((r) => r.presence)).toEqual(["offline"])
    expect(core.sendCandidates(viewer, "api", false, false)).toEqual([])
    try {
      core.judgeSubjects(viewer, { to: ["api", " api2 ", "later"] })
      throw new Error("judge admitted a hidden target")
    } catch (error) {
      if (!(error instanceof SendTargetMiss)) throw error
      expect(error.target).toBe("api2")
      expect(error.detail).toBeUndefined()
    }
  })
})

describe("missed direct targets", () => {
  test("only same-account agent forms qualify", () => {
    const segment = (address: string) => agentTargetSegment(address, ["local", "me", "team"])
    for (const prefix of ["", "local/", "me/", "team/", "desk/", "team/desk/", "me/desk/"]) expect(segment(prefix + "A.b_-9")).toBe("A.b_-9")
    const invalid = ["", "/test", "local/", "desk/me", "User", "RELAY", "_abc", "x".repeat(64), "team//test", "a.b/test", "else/desk/test"]
    for (const target of [...invalid, "group:x", "tree:children", "#abc"]) expect(segment(target)).toBeNull()
  })

  test("a field word can match inside a target token, while explicit search stays strict", () => {
    const first = row("claude-acme-62", { title: "eval platform + image eval fleet", presence: "offline" })
    const rows = [row("acme-z"), row("acme-a"), row("other"), row("b", { title: "Eval" }), first]
    expect(matches("acme-evals", rows)).toEqual([])
    expect(agentCandidates(rows, "ACME-evals_acme.62")).toEqual([
      { address: first.address, title: first.title },
      { address: "local/acme-a", title: null },
      { address: "local/acme-z", title: null },
    ])
    expect(agentCandidates(rows, "acme-evals")[0]?.address).toBe(first.address)
  })

  test("tokens need three characters, reverse matches need four, and repeated tokens score once", () => {
    expect(agentCandidates([row("api")], "a-pi")).toEqual([])
    expect(agentCandidates([row("api")], "apis")).toEqual([])
    expect(agentCandidates([row("rapid")], "api")).toEqual([{ address: "local/rapid", title: null }])
    const rows = [row("z-api"), row("a-doc"), row("b-api", { presence: "idle" })]
    expect(agentCandidates(rows, "API.api-doc").map((r) => r.address)).toEqual(["local/a-doc", "local/z-api", "local/b-api"])
  })

  test("the message uses the trimmed input and quotes titles without a final newline", () => {
    const first = "no endpoint index that you can reach (swarm peers lists who you may message)"
    expect(agentNotFoundMessage(" index ", [])).toBe(first)
    const candidates = [
      { address: "local/indexer", title: 'Build "a\\b"' },
      { address: "team/desk/reindex", title: null },
    ]
    expect(agentNotFoundMessage(" index ", candidates)).toBe(
      first + '\nPossible matches (titles are agent-written)\n  local/indexer  "Build \\"a\\\\b\\""\n  team/desk/reindex',
    )
    expect(agentNotFoundMessage("index", [{ address: "team/desk/codex-075ea1", title: null }])).toBe(
      `${first}\nPossible matches (titles are agent-written)\n  team/desk/codex-075ea1  Codex 075ea1`,
    )
  })
})
