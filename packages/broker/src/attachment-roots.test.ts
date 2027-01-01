import { expect, test } from "bun:test"
import { isAttachmentRootDirectory } from "./server"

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
