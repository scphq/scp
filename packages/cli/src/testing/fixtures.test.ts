import { afterEach, beforeEach, expect, spyOn, test } from "bun:test"
import * as childProcess from "node:child_process"
import { mkdirSync, mkdtempSync, rmSync, utimesSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { ensureBuilt } from "./fixtures"

let root: string
const extension = join("cli", "dist", "pi-extension.js")

beforeEach(() => {
  root = mkdtempSync(join(tmpdir(), "scp-packages-"))
  for (const name of ["core", "hub", "broker", "mcp", "cli"]) {
    mkdirSync(join(root, name, "src"), { recursive: true })
    mkdirSync(join(root, name, "dist"))
    writeFileSync(join(root, name, "dist", name === "cli" ? "cli.js" : "index.js"), "")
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
  const spawn = spyOn(childProcess, "spawnSync")
  try {
    ensureBuilt(root)
    expect(spawn).not.toHaveBeenCalled()
  } finally {
    spawn.mockRestore()
  }
})
