import { expect, test } from "bun:test"
import { canonical, type ProcessObservation } from "@scp-dev/core"
import { auxvClockTicks, linuxObservation, parseLinuxStart, parseMacStarts, ProcessReader, readProcessKey } from "./process-key"

const boot = "00000000-0000-0000-0000-000000000001"
const stat = (state: string, ticks: string) => `42 (a ) very odd (name)) ${state} ${"0 ".repeat(18)}${ticks} 99 0\n`
const start = { pid: 42, key: "pid:42:u1704067200", seconds: 1704067200 }

test("Linux reads AT_CLKTCK in native word pairs and stops at AT_NULL", () => {
  for (const width of [4, 8] as const) {
    for (const little of [true, false]) {
      const fixture = Buffer.alloc(6 * width + 1).subarray(1)
      const write = (value: number, index: number) => fixture.writeUInt32LE(value, index * width)
      const put = little ? write : (value: number, index: number) => fixture.writeUInt32BE(value, (index + 1) * width - 4)
      ;[6, 17, 17, 250, 0, 0].forEach(put)
      expect(auxvClockTicks(fixture, width, little)).toBe(250n)
      expect(auxvClockTicks(fixture.subarray(0, 4 * width - 1), width, little)).toBeUndefined()
      put(0, 3)
      expect(auxvClockTicks(fixture, width, little)).toBeUndefined()
      put(100, 3)
      put(0, 0)
      expect(auxvClockTicks(fixture, width, little)).toBeUndefined()
    }
  }
})

test("Linux keeps ticks lossless, validates the PID and reads after the last parenthesis", () => {
  const value = parseLinuxStart(42, boot, stat("S", "36"))!
  expect(value).toEqual({ key: "pid:42:b0000000000000000000000001-10", ticks: 36n })
  expect(linuxObservation(42, value, "btime 1704067199\n", 32n)?.seconds).toBe(start.seconds)
  expect(linuxObservation(42, value, "btime 0\n", 0n)).toBeUndefined()
  expect(linuxObservation(42, value, "btime ?", 100n)).toBeUndefined()
  expect(parseLinuxStart(42, boot, stat("R", "18446744073709551615"))?.ticks).toBe(18446744073709551615n)
  expect(parseLinuxStart(42, boot, stat("R", "18446744073709551616"))).toBeUndefined()
  expect(parseLinuxStart(42, boot, stat("Z", "36"))).toBeUndefined()
  expect(parseLinuxStart(42, boot, stat("X", "36"))).toBeUndefined()
  expect(parseLinuxStart(42, boot, "42 (short) S 1 1 1")).toBeUndefined()
  expect(parseLinuxStart(43, boot, stat("S", "36"))).toBeUndefined()
  expect(parseLinuxStart(42, boot.replace("-", ""), stat("S", "36"))).toBeUndefined()
  expect(parseLinuxStart(42, boot.replace("1", "2"), stat("S", "36"))?.key).not.toBe(value.key)
})

test("macOS UTC records are keyed by PID, with absent, zombie, duplicate and incomplete records omitted", () => {
  const line = "   42 Ss+  Mon Jan  1 00:00:00 2024    \n"
  expect(parseMacStarts(line, [42]).get(42)).toEqual(start)
  for (const bad of [line + line, line.trim(), line.replace("Ss+", "Z"), line.replace("42", "41"), line.replace("Mon", "Sun"), ""]) {
    expect(parseMacStarts(bad, [42]).size).toBe(0)
  }
})

test("macOS coalesces concurrent reads, batches, checks presence and refreshes at 60 seconds or before merge", async () => {
  let now = 0
  let alive = true
  const calls: number[][] = []
  const reader = new ProcessReader(
    "darwin",
    async (pids) => {
      calls.push(pids)
      return new Map([[42, start]])
    },
    () => alive,
    () => now,
  )
  const [a, b] = await Promise.all([reader.sample([42, 43]), reader.sample([42])])
  expect(a.get(42)).toEqual(start)
  expect(a.get(43)).toBeUndefined()
  expect(b.get(42)).toEqual(start)
  expect(calls).toEqual([[42, 43]])
  now = 59_999
  for (let i = 0; i < 10; i++) expect((await reader.sample([42])).get(42)).toEqual(start)
  expect(reader.liveness(42)).toEqual(start)
  expect(calls).toHaveLength(1)
  now++
  await reader.sample([42])
  const confirmed = await Promise.all([reader.sample([42], true), reader.sample([42], true)])
  for (const batch of confirmed) expect(batch.get(42)).toEqual(start)
  alive = false
  await reader.sample([42])
  expect(calls).toEqual([[42, 43], [42], [42], [42]])
})

test("macOS delivers each batch to its waiters when a fresh read overlaps", async () => {
  for (const confirmFirst of [true, false]) {
    const first = Promise.withResolvers<Map<number, ProcessObservation>>()
    const confirm = Promise.withResolvers<Map<number, ProcessObservation>>()
    let reads = 0
    const reader = new ProcessReader(
      "darwin",
      () => (++reads === 1 ? first : confirm).promise,
      () => true,
    )
    const batch = reader.sample([42, 43])
    const shared = reader.sample([42])
    const fresh = reader.sample([42], true)
    const newer = { ...start, seconds: start.seconds + 2, key: "pid:42:u1704067202" }
    if (confirmFirst) {
      confirm.resolve(new Map([[42, newer]]))
      expect((await fresh).get(42)).toEqual(newer)
    }
    first.resolve(
      new Map([
        [42, start],
        [43, start],
      ]),
    )
    for (const result of await Promise.all([batch, shared])) expect([...result]).toEqual([[42, start]])
    if (!confirmFirst) {
      expect(reader.liveness(42)).toBeNull()
      confirm.resolve(new Map([[42, newer]]))
    }
    expect((await fresh).get(42)).toEqual(newer)
    expect(reader.liveness(42)).toEqual(newer)
    expect(reads).toBe(2)
  }
})

test("macOS invalidates a changed UTC start on refresh even without a process table update", async () => {
  for (const fresh of [true, false]) {
    let observed = start
    let reads = 0
    let now = 0
    const reader = new ProcessReader(
      "darwin",
      async () => {
        reads++
        return new Map([[42, observed]])
      },
      () => true,
      () => now,
    )
    expect((await reader.sample([42])).get(42)).toEqual(start)
    observed = { ...start, seconds: start.seconds + 2, key: "pid:42:u1704067202" }
    if (!fresh) now = 60_000
    expect((await reader.sample([42], fresh)).get(42)).toEqual(observed)
    expect((await reader.sample([42])).get(42)).toEqual(observed)
    expect(reads).toBe(3)
    expect(reader.liveness(42)).toEqual(observed)
  }
})

test("macOS drops a reused PID's cached and pending starts even when the PID stays present", async () => {
  let local = "first"
  let observed = start
  const reader = new ProcessReader(
    "darwin",
    async () => new Map([[42, observed]]),
    () => true,
    Date.now,
    () => local,
  )
  expect((await reader.sample([42])).get(42)).toEqual(start)
  local = "second"
  observed = { ...start, seconds: start.seconds + 2, key: "pid:42:u1704067202" }
  expect(reader.liveness(42)).toBeNull()
  expect((await reader.sample([42])).get(42)).toEqual(observed)
  const refresh = reader.sample([42], true)
  expect(reader.liveness(42)).toBeNull()
  local = "third"
  expect((await refresh).size).toBe(0)
  observed = start
  expect((await reader.sample([42])).get(42)).toEqual(start)
})

test("macOS liveness distinguishes a pending read from a failed one and retries after failure", async () => {
  let now = 0
  let reads = 0
  const reader = new ProcessReader(
    "darwin",
    async () => (++reads === 1 ? new Map() : new Map([[42, start]])),
    () => true,
    () => now,
  )
  expect(reader.liveness(42)).toBeNull()
  expect((await reader.sample([42])).size).toBe(0)
  expect(reader.liveness(42)).toBeUndefined()
  now += 1000
  expect(reader.liveness(42)).toBeNull()
  expect((await reader.sample([42])).get(42)).toEqual(start)
  expect(reader.liveness(42)).toEqual(start)
  expect(reads).toBe(2)
})

test("macOS a shorter deadline cannot wait out another request", async () => {
  const gate = Promise.withResolvers<Map<number, ProcessObservation>>()
  const reader = new ProcessReader("darwin", () => gate.promise)
  const first = reader.sample([42])
  expect((await reader.sample([42], false, Date.now() + 10)).size).toBe(0)
  gate.resolve(new Map([[42, start]]))
  expect((await first).get(42)).toEqual(start)
  const unavailable = new ProcessReader("darwin", async () => {
    throw new Error("unreadable")
  })
  expect((await unavailable.sample([42])).size).toBe(0)
})

test.skipIf(!["darwin", "linux"].includes(process.platform))("the client and broker agree on this process", async () => {
  const key = readProcessKey(process.pid)
  expect(key).toBeString()
  const observed = (await new ProcessReader().sample([process.pid])).get(process.pid)
  expect(canonical(key!, null, observed)).toBe(key)
  expect(readProcessKey(0)).toBeUndefined()
  expect(readProcessKey(process.pid, 0)).toBeUndefined()
})
