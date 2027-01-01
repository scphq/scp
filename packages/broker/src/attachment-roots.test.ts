import { expect, test } from "bun:test"
import { attachmentRoots, isAttachmentRootDirectory } from "./server"

test("attachment roots exclude drive roots on Windows", () => {
  for (const path of ["C:\\", "c:/", "D:\\"]) expect(isAttachmentRootDirectory(path, "win32")).toBe(true)
  expect(isAttachmentRootDirectory("C:\\work", "win32")).toBe(false)
})

test("only a single slash is a POSIX root directory", () => {
  for (const platform of ["darwin", "linux"] as const) {
    expect(isAttachmentRootDirectory("/", platform)).toBe(true)
    for (const path of ["//", "/a", "C:\\"]) expect(isAttachmentRootDirectory(path, platform)).toBe(false)
  }
})

for (const [platform, root, work, home] of [
  ["win32", "C:\\", "C:\\work", "C:\\home"],
  ["linux", "/", "/work", "/home"],
  ["darwin", "/", "/work", "/home"],
] as const) {
  test(`attachment roots exclude the filesystem root and home on ${platform}`, () => {
    const roots = attachmentRoots(
      () => [root, work, home],
      [() => home],
      platform,
      (path) => path,
    )
    expect(roots).toEqual([work])
  })
}

test("attachment roots resolve homes first and keep unresolved absolute paths in order", () => {
  const calls: string[] = []
  const roots = attachmentRoots(
    () => {
      calls.push("candidates")
      return [undefined, "relative", "/alias", "/missing", "/dir", "/account", "/root"]
    },
    [() => "/home", () => "/account"],
    "linux",
    (path) => {
      calls.push(path)
      if (path === "/missing") throw new Error("missing")
      if (path === "/alias" || path === "/home") return "/real"
      if (path === "/root") return "/"
      return path
    },
  )
  expect(calls).toEqual(["/home", "/account", "candidates", "/alias", "/missing", "/dir", "/account", "/root"])
  expect(roots).toEqual(["/missing", "/dir"])
})
