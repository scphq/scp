import { expect, test } from "bun:test"
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { delimiter, join } from "node:path"
import { defaultProgram, pathCandidates, whichOnPath } from "./path-lookup"

test("Windows looks up extensionless names only with PATHEXT suffixes", () => {
  const candidates = pathCandidates("claude", "win32")
  expect(candidates).not.toContain("claude")
  expect(candidates).toEqual(["claude.COM", "claude.EXE", "claude.BAT", "claude.CMD"])
})

test("Windows preserves explicit extensions", () => {
  expect(pathCandidates("claude.exe", "win32")).toEqual(["claude.exe"])
  expect(pathCandidates("tool.cmd", "win32")).toEqual(["tool.cmd"])
})

test("Linux and macOS preserve names with or without extensions", () => {
  for (const platform of ["linux", "darwin"] as const) {
    expect(pathCandidates("claude", platform)).toEqual(["claude"])
    expect(pathCandidates("claude.exe", platform)).toEqual(["claude.exe"])
    expect(pathCandidates("claude", platform, { PATHEXT: ".CMD;.EXE" })).toEqual(["claude"])
    expect(defaultProgram("codex", {}, platform)).toBe("codex")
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

    const name = process.platform === "win32" ? "claude.EXE" : "claude"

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

test("Windows uses the default extensions for absent or empty PATHEXT", () => {
  for (const PATHEXT of [undefined, "", ";;;", " ; ; "]) {
    expect(pathCandidates("tool", "win32", { PATHEXT })).toEqual(["tool.COM", "tool.EXE", "tool.BAT", "tool.CMD"])
  }
})

test("Windows ignores empty and duplicate extensions without changing their case", () => {
  expect(pathCandidates("tool", "win32", { PATHEXT: ";.cmd;;.EXE;.CMD;" })).toEqual(["tool.cmd", "tool.EXE"])
})

test("Windows tries PATHEXT in order within a directory and preserves an explicit extension", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))
  try {
    const cmd = join(root, "claude.CMD")
    const exe = join(root, "claude.EXE")
    writeFileSync(cmd, "")
    writeFileSync(exe, "")
    expect(whichOnPath("claude", { PATH: root, PATHEXT: ".CMD;.EXE" }, "win32")).toBe(cmd)
    expect(whichOnPath("claude", { PATH: root }, "win32")).toBe(exe)
    expect(whichOnPath("claude.CMD", { PATH: root, PATHEXT: ".EXE" }, "win32")).toBe(cmd)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test("Windows searches earlier PATH directories before later ones with preferred extensions", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))
  try {
    const later = join(root, "later")
    mkdirSync(later)
    const cmd = join(root, "codex.CMD")
    writeFileSync(cmd, "")
    writeFileSync(join(later, "codex.EXE"), "")
    const env = { Path: [root, later].join(";"), PathExt: ".EXE;.CMD" }
    expect(whichOnPath("codex", env, "win32")).toBe(cmd)
    expect(defaultProgram("codex", env, "win32")).toBe(cmd)
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test("Windows skips directories, unlisted extensions and extensionless scripts", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))
  try {
    mkdirSync(join(root, "claude.cmd"))
    writeFileSync(join(root, "claude.ps1"), "", { mode: 0o755 })
    writeFileSync(join(root, "claude"), "", { mode: 0o755 })
    expect(whichOnPath("claude", { PATH: root, PATHEXT: ".cmd;.EXE" }, "win32")).toBeUndefined()
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})

test.skipIf(process.platform !== "win32")("win32: PATHEXT matches a mixed-case filename", () => {
  const root = mkdtempSync(join(tmpdir(), "scp-path-"))
  try {
    writeFileSync(join(root, "ClAuDe.CmD"), "")
    expect(whichOnPath("claude", { PATH: root, PATHEXT: ".cmd;.EXE" })).toBe(join(root, "claude.cmd"))
  } finally {
    rmSync(root, { recursive: true, force: true })
  }
})
