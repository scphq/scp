import { expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { delimiter, join } from "node:path"
import { pathCandidates, whichOnPath } from "./setup"

test("Windows looks up extensionless names only as .exe files", () => {
  const candidates = pathCandidates("claude", "win32")
  expect(candidates).not.toContain("claude")
  expect(candidates).toEqual(["claude.exe"])
})

test("Windows preserves explicit extensions", () => {
  expect(pathCandidates("claude.exe", "win32")).toEqual(["claude.exe"])
  expect(pathCandidates("tool.cmd", "win32")).toEqual(["tool.cmd"])
})

test("Linux and macOS preserve names with or without extensions", () => {
  for (const platform of ["linux", "darwin"] as const) {
    expect(pathCandidates("claude", platform)).toEqual(["claude"])
    expect(pathCandidates("claude.exe", platform)).toEqual(["claude.exe"])
  }
})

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
    })

    expect(found?.toLowerCase()).toBe(target.toLowerCase())
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test("returns undefined when PATH is missing or empty", () => {
  expect(whichOnPath("claude", {})).toBeUndefined()
  expect(whichOnPath("claude", { PATH: "" })).toBeUndefined()
})

test("preserves PATH order and handles paths containing spaces", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))

  try {
    const first = join(root, "first directory")
    const second = join(root, "second directory")

    mkdirSync(first)
    mkdirSync(second)

    const name = process.platform === "win32" ? "claude.exe" : "claude"

    writeFileSync(join(first, name), "", { mode: 0o755 })
    writeFileSync(join(second, name), "", { mode: 0o755 })

    expect(
      whichOnPath("claude", {
        PATH: [first, second].join(delimiter),
      }),
    ).toBe(join(first, name))

    expect(
      whichOnPath("claude", {
        PATH: [second, first].join(delimiter),
      }),
    ).toBe(join(second, name))
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test("rejects directories and missing executables", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))

  try {
    mkdirSync(join(root, "claude"))
    mkdirSync(join(root, "claude.exe"))

    expect(whichOnPath("claude", { PATH: root })).toBeUndefined()
    expect(whichOnPath("missing", { PATH: root })).toBeUndefined()
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
