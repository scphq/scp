import { Database } from "bun:sqlite"
import { expect, test } from "bun:test"
import { isDriveRoot, isHarnessPath, isWindowsTranscript, RelayCore, reviveRecord } from "./index"
import type { Sql, SqlValue } from "./sql"
import paths from "./testing/fixtures/harness-paths.json"
import transcripts from "./testing/fixtures/harness-transcripts.json"

const platforms = ["win32", "darwin", "linux"] as const

test("harness paths and resolved drive roots", () => {
  expect(paths.length).toBeGreaterThan(0)
  for (const { path, posix, win32, root } of paths) {
    expect(posix, path).toBe(path.startsWith("/"))
    for (const platform of platforms) expect(isHarnessPath(path, platform), path).toBe(platform === "win32" ? win32 : posix)
    expect(isHarnessPath(path), path).toBe(process.platform === "win32" ? win32 : posix)
    expect(isDriveRoot(path), path).toBe(root)
  }
})

test("Windows transcripts match the exact session filename", () => {
  expect(transcripts.length).toBeGreaterThan(0)
  for (const { path, session, win32 } of transcripts) expect(isWindowsTranscript(path, session), path).toBe(win32)
})

function setup(platform: string) {
  const db = new Database(":memory:")
  const sql: Sql = { all: <T>(query: string, ...params: SqlValue[]) => db.query(query).all(...params) as T[] }
  const core = new RelayCore(sql, { platform, hash: (value) => new Bun.CryptoHasher("sha256").update(value).digest("hex") })
  core.migrate()
  return { core, db }
}

test("local and mirrored sources report the platform transcript stored by event", () => {
  expect(transcripts.length).toBeGreaterThan(0)
  for (const platform of platforms) {
    const { core, db } = setup(platform)
    try {
      for (const [i, { path, session, win32, posix_limited }] of transcripts.entries()) {
        const { id } = core.claim({ handle: `lane-${i}`, harness: "codex" }).endpoint
        core.event(id, { kind: "note", session_id: session, transcript_path: path })
        // A session containing a separator cannot reach the transcript check.
        const accepted = platform === "win32" ? win32 : posix_limited && !/[\\/]/.test(session)
        expect(core.objLocalSource(id)?.transcript, path).toBe(accepted ? path : null)
        expect(core.objLocalSource(id, true)?.transcript, path).toBe(accepted ? path : null)
      }
    } finally {
      db.close()
    }
  }
})

test("mirrored sources recheck the stored transcript against the session", () => {
  for (const platform of platforms) {
    const { core, db } = setup(platform)
    try {
      const { id } = core.claim({ handle: "lane", harness: "codex" }).endpoint
      const path = platform === "win32" ? "C:\\other.jsonl" : "/other.jsonl"
      core.event(id, { kind: "note", session_id: "s" })
      db.query("UPDATE endpoints SET harness_transcript = ? WHERE id = ?").run(path, id)
      expect(core.objLocalSource(id)?.transcript).toBe(path)
      expect(core.objLocalSource(id, true)?.transcript).toBeNull()
    } finally {
      db.close()
    }
  }
})

for (const length of [4096, 4097]) {
  test(`transcript limit at ${length} UTF-16 units`, () => {
    for (const platform of platforms) {
      const { core, db } = setup(platform)
      try {
        const { id } = core.claim({ handle: "lane", harness: "codex" }).endpoint
        const base = platform === "win32" ? "C:/📂" : "/📂"
        const path = `${base.padEnd(length - "/s.jsonl".length, "a")}/s.jsonl`
        if (platform === "win32") expect(isWindowsTranscript(path, "s")).toBe(length === 4096)
        core.event(id, { kind: "note", session_id: "s", transcript_path: path })
        expect(core.objLocalSource(id)?.transcript).toBe(length === 4096 ? path : null)
      } finally {
        db.close()
      }
    }
  })
}

const reference = (cwd: string) => JSON.stringify({ harness: "codex", session: "s", argv: ["codex"], cwd })

test("reviveRecord accepts only spawn directories for its platform", () => {
  expect(paths.length).toBeGreaterThan(0)
  for (const { path, win32, root, posix } of paths) {
    for (const platform of platforms) {
      const accepted = platform === "win32" ? win32 && !root : posix
      expect(reviveRecord(reference(path), platform)?.cwd, path).toBe(accepted ? path : undefined)
    }
  }
})

test("hibernate and hibernateHeld recover the revive session and cwd", () => {
  for (const platform of platforms) {
    const { core, db } = setup(platform)
    try {
      const cwd = platform === "win32" ? "C:\\work" : "/work"
      const ref = reference(cwd)
      const lane = core.claim({ handle: "lane", harness: "codex" }).endpoint
      const held = core.claim({ handle: "held", harness: "codex" }).endpoint
      core.hibernate({ kind: "endpoint", id: lane.id, auth: "session" }, { wake: "revive", ref })
      core.setWake(held.id, "spawn-resume", { ref })
      core.hibernateHeld(held.id)
      for (const { id } of [lane, held]) expect(core.objLocalSource(id, true)).toMatchObject({ session: "s", cwd, revivable: true, revived: true })
    } finally {
      db.close()
    }
  }
})
