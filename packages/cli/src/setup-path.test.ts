import { expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { delimiter, join } from "node:path"
import { whichOnPath } from "./setup"

test("finds an executable using the native PATH delimiter", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))

  try {
    const first = join(root, "first")
    const second = join(root, "second")

    mkdirSync(first)
    mkdirSync(second)

    const name = process.platform === "win32" ? "claude.exe" : "claude"
    const target = join(second, name)

    writeFileSync(target, "", { mode: 0o755 })

    expect(
      whichOnPath(name, {
        PATH: [first, second].join(delimiter),
      }),
    ).toBe(target)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test.skipIf(process.platform !== "win32")("finds a Windows executable without its extension", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))

  try {
    const target = join(root, "claude.exe")

    writeFileSync(target, "")

    const found = whichOnPath("claude", {
      PATH: root,
      PATHEXT: ".EXE",
    })

    expect(found?.toLowerCase()).toBe(target.toLowerCase())
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})