import { calendarSeconds, linuxProcessKey, macProcessKey, type ProcessObservation } from "@scp-dev/core"
import { execFile, execFileSync } from "node:child_process"
import { readFileSync } from "node:fs"

const env = { PATH: "/usr/bin:/bin", LC_ALL: "C", TZ: "UTC0" }
const timeout = 500
const maxBuffer = 32 * 1024
const batchSize = 128
const psArgs = (pids: number[]) => ["-p", pids.join(","), "-o", "pid=,stat=,lstart="]

export function parseMacStarts(output: string, pids: number[]): Map<number, ProcessObservation> {
  const wanted = new Set(pids)
  const seen = new Set<number>()
  const rows = new Map<number, ProcessObservation>()
  if (!output.endsWith("\n")) return rows
  for (const line of output.split("\n")) {
    const match = /^\s*([1-9]\d*)\s+(\S+)\s+(.+?)\s*$/.exec(line)
    if (!match) continue
    const pid = Number(match[1])
    if (!wanted.has(pid)) continue
    if (seen.has(pid)) {
      rows.delete(pid)
      continue
    }
    seen.add(pid)
    if (!/^[IDRSTUW]/.test(match[2]!)) continue
    const seconds = calendarSeconds(match[3]!.replace(/\s+/g, "-"))
    if (seconds === undefined) continue
    const key = macProcessKey(pid, seconds)
    if (key) rows.set(pid, { pid, key, seconds })
  }
  return rows
}

export function parseLinuxStart(pid: number, boot: string, stat: string): { key: string; ticks: bigint } | undefined {
  if (!/^[\da-f]{8}-[\da-f]{4}-[\da-f]{4}-[\da-f]{4}-[\da-f]{12}$/i.test(boot)) return
  const end = stat.lastIndexOf(")")
  if (!stat.startsWith(`${pid} (`) || end < 0 || !stat.startsWith(") ", end)) return
  const fields = stat
    .slice(end + 2)
    .trimEnd()
    .split(" ")
  if (!/^[RSDTtWPI]$/.test(fields[0]!) || !/^\d{1,20}$/.test(fields[19]!)) return
  const ticks = BigInt(fields[19]!)
  const key = linuxProcessKey(pid, BigInt(`0x${boot.replaceAll("-", "")}`), ticks)
  if (key) return { key, ticks }
}

export function linuxObservation(pid: number, start: { key: string; ticks: bigint }, stat: string, hz: bigint): ProcessObservation | undefined {
  const btime = /^btime (\d{1,20})$/m.exec(stat)?.[1]
  if (!btime || hz <= 0n) return
  const seconds = Number(BigInt(btime) + start.ticks / hz)
  if (Number.isSafeInteger(seconds)) return { pid, key: start.key, seconds }
}

let frequency: bigint | undefined
let bootId: string | undefined
function linuxStart(pid: number) {
  bootId ??= readFileSync("/proc/sys/kernel/random/boot_id", "utf8").trim()
  return parseLinuxStart(pid, bootId, readFileSync(`/proc/${pid}/stat`, "utf8"))
}

function readLinux(pid: number) {
  try {
    const start = linuxStart(pid)
    if (!start) return
    if (!frequency) {
      const hz = execFileSync("/usr/bin/getconf", ["CLK_TCK"], { env, timeout, maxBuffer, encoding: "utf8" }).trim()
      if (!/^[1-9]\d{0,8}$/.test(hz)) return
      frequency = BigInt(hz)
    }
    return linuxObservation(pid, start, readFileSync("/proc/stat", "utf8"), frequency)
  } catch {
    return
  }
}

/** Opt-in read for a local client's final harness PID. */
export function readProcessKey(pid: number, budget = timeout): string | undefined {
  if (!Number.isInteger(pid) || pid <= 0 || pid > 2147483647 || budget < 1) return
  try {
    if (process.platform === "linux") return linuxStart(pid)?.key
    if (process.platform === "darwin") {
      const output = execFileSync("/bin/ps", psArgs([pid]), { env, timeout: Math.min(timeout, Math.floor(budget)), maxBuffer, encoding: "utf8" })
      return parseMacStarts(output, [pid]).get(pid)?.key
    }
  } catch {
    return
  }
}

function readMac(pids: number[], budget: number): Promise<Map<number, ProcessObservation>> {
  return new Promise((resolve) => {
    execFile("/bin/ps", psArgs(pids), { env, timeout: budget, maxBuffer }, (error, output) => resolve(error ? new Map() : parseMacStarts(output, pids)))
  })
}

function present(pid: number): boolean {
  try {
    process.kill(pid, 0)
    return true
  } catch {
    return false
  }
}

type Observations = Map<number, ProcessObservation>

export class ProcessReader {
  private cache = new Map<number, { at: number; value: ProcessObservation }>()
  private pending = new Map<number, Promise<Observations>>()

  constructor(
    private platform = process.platform,
    private read = readMac,
    private alive = present,
    private now = Date.now,
  ) {}

  private cached(pid: number): ProcessObservation | undefined {
    const entry = this.cache.get(pid)
    if (!entry) return
    const age = this.now() - entry.at
    if (age >= 0 && age < 60_000 && this.alive(pid)) return entry.value
    this.cache.delete(pid)
  }

  liveness(pid: number): ProcessObservation | undefined {
    if (this.platform === "linux") return readLinux(pid)
    if (this.platform !== "darwin") return
    const value = this.cached(pid)
    if (!value && !this.pending.has(pid)) void this.sample([pid])
    return value
  }

  async sample(pids: number[], fresh = false, ends = this.now() + timeout): Promise<Observations> {
    const result: Observations = new Map()
    const missing: number[] = []
    const waits = new Set<Promise<Observations>>()
    for (const pid of new Set(pids)) {
      if (!Number.isInteger(pid) || pid <= 0 || pid > 2147483647 || this.now() >= ends) continue
      if (this.platform === "linux") {
        const value = readLinux(pid)
        if (value) result.set(pid, value)
      } else if (this.platform === "darwin") {
        const value = !fresh && this.cached(pid)
        const pending = !fresh && this.pending.get(pid)
        if (value) result.set(pid, value)
        else if (pending) waits.add(pending)
        else missing.push(pid)
      }
    }
    for (let i = 0; i < missing.length; i += batchSize) {
      const batch = missing.slice(i, i + batchSize)
      const at = this.now()
      const budget = Math.min(timeout, Math.floor(ends - at))
      if (budget < 1) break
      const request = this.read(batch, budget)
        .catch(() => new Map<number, ProcessObservation>())
        .then((rows) => {
          for (const pid of batch) {
            if (this.pending.get(pid) !== request) continue
            this.pending.delete(pid)
            const value = rows.get(pid)
            if (value) {
              if (this.cache.size >= 4096) this.cache.delete(this.cache.keys().next().value!)
              this.cache.set(pid, { at, value })
            } else this.cache.delete(pid)
          }
          return rows
        })
      for (const pid of batch) this.pending.set(pid, request)
      waits.add(request)
    }
    if (!waits.size) return result
    let timer: ReturnType<typeof setTimeout> | undefined
    try {
      const batches = await Promise.race([
        Promise.all(waits),
        new Promise<Observations[]>((resolve) => {
          timer = setTimeout(() => resolve([]), Math.max(0, Math.min(timeout, ends - this.now())))
        }),
      ])
      for (const rows of batches)
        for (const pid of pids) {
          const value = rows.get(pid)
          if (value) result.set(pid, value)
        }
      return result
    } finally {
      clearTimeout(timer)
    }
  }
}
