import { expect, test } from "bun:test"
import { codeLabel, drawHandle, shownTitle } from "./agent-code"
import { listLine, ownTitle, titleNote } from "./mcp-tools"
import { type EndpointView, type PeekResult, validHandle } from "./protocol"
import { wrapPeek } from "./render"
import fixture from "./testing/fixtures/agent-code.json"
import draws from "./testing/fixtures/draw-handle.json"

test("draws valid handles with mixed six-hex codes", () => {
  for (const { harness, prefix } of draws) {
    const handles = new Set<string>()
    for (let i = 0; i < 16; i++) {
      const handle = drawHandle(harness)
      expect(validHandle(handle)).toBe(true)
      expect(handle.slice(0, -7)).toBe(prefix)
      expect(handle.slice(-7)).toMatch(/^-(?=[a-f]*[0-9])(?=[0-9]*[a-f])[a-f0-9]{6}$/)
      handles.add(handle)
    }
    expect(handles.size).toBeGreaterThan(1)
  }
})

test("a handle of a known harness and a code has a label", () => {
  for (const { address, label } of fixture.labels) expect([address, codeLabel(address)]).toEqual([address, label])
  for (const [short, words] of Object.entries(fixture.words)) expect(codeLabel(`local/${short}-3fa9c2`)).toBe(`${words} 3fa9c2`)
})

test("a title comes before the label", () => {
  expect(shownTitle({ address: "local/claude-3fa9c2", title: "Index docs" })).toBe("Index docs")
  expect(shownTitle({ address: "local/claude-3fa9c2", title: null })).toBe("Claude 3fa9c2")
  expect(shownTitle({ address: "local/claude-3fa9c2", title: "" })).toBe("Claude 3fa9c2")
  expect(shownTitle({ address: "local/claude-fern", title: null })).toBeNull()
})

test("a label goes without quotes and whoami still says none", () => {
  const coded = { address: "local/claude-3fa9c2", title: null }
  expect([titleNote(coded), ownTitle(coded)]).toEqual(["title Claude 3fa9c2", "none, shown as Claude 3fa9c2"])
  const titled = { ...coded, title: 'Index "docs"' }
  expect([titleNote(titled), ownTitle(titled)]).toEqual(['title "Index \\"docs\\""', '"Index \\"docs\\""'])
  expect([titleNote({ address: "local/indexer", title: null }), ownTitle({ address: "local/indexer", title: null })]).toEqual(["", "none"])
  expect(listLine({ id: "ep_1", ...coded, kind: "agent", harness: "claude-code", presence: "online", labels: {} } as unknown as EndpointView)).toBe(
    "local/claude-3fa9c2  claude-code  online  title Claude 3fa9c2",
  )
})

test("a peek names an untitled agent by its label, unless there is nothing to show", () => {
  const peek = { endpoint: "local/claude-3fa9c2", at: "t", source: "digest", turns: [], recent_tools: [], status: null, title: null, unread: 0 }
  const lines = (extra: object) =>
    wrapPeek({ ...peek, ...extra } as unknown as PeekResult)
      .split("\n")
      .slice(1, -1)
  expect(lines({})).toEqual(["[nothing to show]"])
  expect(lines({ unread: 2 })).toEqual(["[title: Claude 3fa9c2]", "[unread: 2]"])
  expect(lines({ recent_tools: ["Edit"] })).toEqual(["[tools since: Edit]", "[title: Claude 3fa9c2]"])
  expect(lines({ title: "Docs" })).toEqual(["[title: Docs]"])
  expect(lines({ endpoint: "local/a", unread: 2 })).toEqual(["[unread: 2]"])
})
