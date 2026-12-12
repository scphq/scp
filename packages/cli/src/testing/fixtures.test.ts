import { afterEach, beforeEach, expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, rmSync, statSync, utimesSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { ensureBuilt } from "./fixtures"

let root: string
const extension = join("cli", "dist", "pi-extension.js")
const packages = ["core", "hub", "broker", "mcp", "cli"]

function entry(name: string) {
  return join(root, name, "dist", name === "cli" ? "cli.js" : "index.js")
}

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "scp-packages-"))
  for (const name of packages) {
    mkdirSync(join(root, name, "src"), { recursive: true })
    mkdirSync(join(root, name, "dist"))
    writeFileSync(entry(name), "")
  }
  mkdirSync(join(root, "pi", "src"), { recursive: true })
  writeFileSync(join(root, "pi", "src", "index.ts"), "")
})

afterEach(() => rmSync(root, { recursive: true, force: true }))

test("ensureBuilt names the missing entry and the build command", () => {
  expect(() => ensureBuilt(root)).toThrow(`${extension} is missing. Run bun run build:packages`)
})

test("ensureBuilt rejects an extension older than its source", () => {
  const file = join(root, extension)
  writeFileSync(file, "")
  utimesSync(file, 1, 1)
  expect(() => ensureBuilt(root)).toThrow(`${extension} is stale. Run bun run build:packages`)
})

test("ensureBuilt accepts fresh entries without starting a build", () => {
  writeFileSync(join(root, extension), "")
  utimesSync(join(root, "pi", "src", "index.ts"), 1, 1)
  const files = [...packages.map(entry), join(root, extension)]
  for (const file of files) utimesSync(file, 2, 2)

  expect(() => ensureBuilt(root)).not.toThrow()
  for (const file of files) expect(statSync(file).mtimeMs).toBe(2000)
})
