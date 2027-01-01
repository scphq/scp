import { expect, test } from "bun:test"
import { isHarnessPath } from "@scp-dev/core"
import paths from "../../core/src/testing/fixtures/harness-paths.json"
import transcripts from "../../core/src/testing/fixtures/harness-transcripts.json"
import { isTranscriptOf, mapHookPayload } from "./hooks"

for (const platform of ["win32", "linux", "darwin"] as const) {
  test(`mapHookPayload cwd on ${platform}`, () => {
    expect(paths.length).toBeGreaterThan(0)
    for (const { path } of paths) {
      const trimmed = path.trim()
      const expected = isHarnessPath(trimmed, platform) ? trimmed : undefined
      for (const payload of [{ cwd: path }, { workspacePaths: [path] }]) expect(mapHookPayload(payload, "SessionStart", platform)?.cwd, path).toBe(expected)
    }
  })

  test(`isTranscriptOf on ${platform}`, () => {
    expect(transcripts.length).toBeGreaterThan(0)
    for (const { path, session, win32, posix_suffix } of transcripts)
      expect(isTranscriptOf(path, session, platform), path).toBe(platform === "win32" ? win32 : posix_suffix)
  })
}
