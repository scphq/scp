export interface ProcessObservation {
  pid: number
  key: string
  seconds: number
}

const FULL = /^pid:([1-9][0-9]{0,9}):([A-Za-z0-9:-]{1,64})$/
const LEGACY = /^([A-Z][a-z]{2})-([A-Z][a-z]{2})-([1-9]|[12][0-9]|3[01])-([01][0-9]|2[0-3]):([0-5][0-9]):([0-5][0-9])-([0-9]{4})$/
const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"]
const WEEK = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"]
const MAX_SECONDS = 253402300799

function validPid(pid: number): boolean {
  return Number.isInteger(pid) && pid > 0 && pid <= 2147483647
}

/** The local calendar fields interpreted as UTC, independent of the host's zone. */
export function calendarSeconds(start: string): number | undefined {
  const match = LEGACY.exec(start)
  if (!match) return
  const month = MONTHS.indexOf(match[2]!)
  const day = Number(match[3])
  const year = Number(match[7])
  if (month < 0 || year < 1970) return
  const leap = year % 4 === 0 && (year % 100 !== 0 || year % 400 === 0)
  const lengths = [31, leap ? 29 : 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31]
  if (day > lengths[month]!) return
  const leaps = (y: number) => Math.floor(y / 4) - Math.floor(y / 100) + Math.floor(y / 400)
  let days = (year - 1970) * 365 + leaps(year - 1) - leaps(1969) + day - 1
  for (let i = 0; i < month; i++) days += lengths[i]!
  if (WEEK[days % 7] !== match[1]) return
  return days * 86400 + Number(match[4]) * 3600 + Number(match[5]) * 60 + Number(match[6])
}

export function legacyOffsetGrade(start: string, seconds: number): "exact" | "near" | "none" {
  const local = calendarSeconds(start)
  if (local === undefined) return "none"
  const delta = local - seconds
  const k = Math.sign(delta) * Math.round(Math.abs(delta) / 900)
  if (k < -48 || k > 56) return "none"
  const remainder = Math.abs(delta - k * 900)
  return remainder === 0 ? "exact" : remainder === 1 ? "near" : "none"
}

export function linuxProcessKey(pid: number, boot: bigint, ticks: bigint): string | undefined {
  if (!validPid(pid) || boot < 0n || boot >= 1n << 128n || ticks < 0n || ticks >= 1n << 64n) return
  return `pid:${pid}:b${boot.toString(36).padStart(25, "0")}-${ticks.toString(36)}`
}

export function macProcessKey(pid: number, seconds: number): string | undefined {
  if (validPid(pid) && Number.isInteger(seconds) && seconds >= 0 && seconds <= MAX_SECONDS) return `pid:${pid}:u${seconds}`
}

function base36(digits: string): bigint {
  let n = 0n
  for (const digit of digits) n = n * 36n + BigInt(Number.parseInt(digit, 36))
  return n
}

export function canonicalPid(key: string, platform?: string): number | undefined {
  const match = FULL.exec(key)
  if (!match) return
  const pid = Number(match[1])
  const suffix = match[2]!
  if (platform === undefined || platform === "darwin") {
    if (/^u[0-9]{1,12}$/.test(suffix) && macProcessKey(pid, Number(suffix.slice(1))) === key) return pid
  }
  if (platform === undefined || platform === "linux") {
    const parts = /^b([0-9a-z]{25})-([0-9a-z]{1,13})$/.exec(suffix)
    if (parts && linuxProcessKey(pid, base36(parts[1]!), base36(parts[2]!)) === key) return pid
  }
}

export function processPid(key: string | null): number | undefined {
  if (!key) return
  const match = FULL.exec(key)
  if (!match || !validPid(Number(match[1]))) return
  return calendarSeconds(match[2]!) !== undefined ? Number(match[1]) : canonicalPid(key)
}

export function validProcessHint(process: unknown, hint: unknown, platform?: string): hint is string {
  if (typeof process !== "string" || typeof hint !== "string") return false
  const pid = canonicalPid(hint, platform)
  return pid !== undefined && Number(FULL.exec(process)?.[1]) === pid
}

export function canonical(process: string, hint: string | null | undefined, observed?: ProcessObservation, nearOk = false): string | undefined {
  if (!observed || (hint != null && hint !== observed.key)) return
  const { pid, key, seconds } = observed
  if (canonicalPid(key) !== pid || !Number.isSafeInteger(seconds) || seconds < 0) return
  if (key.startsWith(`pid:${pid}:u`) && macProcessKey(pid, seconds) !== key) return
  if (process === key) return key
  const match = FULL.exec(process)
  if (!match || Number(match[1]) !== pid) return
  const grade = legacyOffsetGrade(match[2]!, seconds)
  if (grade === "exact" || (grade === "near" && nearOk)) return key
}

function carried(process: string, hint: string | null | undefined, platform?: string): string | undefined {
  if (hint == null) return canonicalPid(process, platform) ? process : undefined
  if (validProcessHint(process, hint, platform) && (!canonicalPid(process) || process === hint)) return hint
}

export function sameInstance(
  left: string,
  leftHint: string | null | undefined,
  right: string,
  rightHint: string | null | undefined,
  observed?: ProcessObservation,
  nearOk = false,
  platform?: string,
): boolean {
  if (left === right) return FULL.test(left)
  const pid = processPid(left)
  if (!pid || processPid(right) !== pid) return false
  const a = carried(left, leftHint, platform)
  if (a && a === carried(right, rightHint, platform)) return true
  return !!canonical(left, leftHint, observed, nearOk) && !!canonical(right, rightHint, observed, nearOk)
}
