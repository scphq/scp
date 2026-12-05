import { spawnSync } from "node:child_process"
import { fstatSync } from "node:fs"
import { CLI_NAME } from "@scp-dev/core"

/** exit code for swarm's own failures, kept apart from a spawned harness's codes */
export const FAILED = 125

/** this CLI as a command line, to start the broker or a child under the same runtime */
export const SELF: string[] = [process.execPath, ...(process.versions.bun ? ["--no-env-file", "--config=/dev/null"] : []), process.argv[1]!]

/**
 * a command's stdout when it exits 0, else undefined; with `timeoutMs`, a command still running then is killed and counts as failed, and
 * output past `maxBuffer` bytes (Node's default 1 MiB) kills it too
 */
export function capture(argv: string[], env?: NodeJS.ProcessEnv, timeoutMs?: number, maxBuffer?: number): string | undefined {
  const result = spawnSync(argv[0]!, argv.slice(1), {
    encoding: "utf8",
    stdio: ["ignore", "pipe", "ignore"],
    ...(env ? { env } : {}),
    ...(timeoutMs ? { timeout: timeoutMs, killSignal: "SIGKILL" as const } : {}),
    ...(maxBuffer ? { maxBuffer } : {}),
  })
  return result.status === 0 ? result.stdout : undefined
}

export function note(message: string): void {
  process.stderr.write(`${message.startsWith(`${CLI_NAME} `) ? "" : `${CLI_NAME}: `}${message}\n`)
}

/** whether the fd is a socket, as Node hands a child's "pipe" stdio */
function isSocket(fd: number): boolean {
  try {
    return fstatSync(fd).isSocket()
  } catch {
    return false
  }
}

type WriteCallback = (error?: Error | null) => void

/** per tracked stream, the callback of its latest non-empty write */
const lastWrites = new WeakMap<NodeJS.WriteStream, Promise<void>>()

/**
 * records, for {@link exitFlushed}, when the stream's latest non-empty write is taken. Under Bun that callback is the only sign that a
 * socket took everything before it: an empty write's callback, `writableLength` and `writableNeedDrain` say nothing of what Bun still holds
 */
export function trackWrites(stream: NodeJS.WriteStream): void {
  if (lastWrites.has(stream)) return
  lastWrites.set(stream, Promise.resolve())
  const write = stream.write.bind(stream) as (chunk: string | Uint8Array, encoding?: BufferEncoding, callback?: WriteCallback) => boolean
  stream.write = ((chunk: string | Uint8Array, encoding?: BufferEncoding | WriteCallback, callback?: WriteCallback) => {
    if (typeof encoding === "function") [encoding, callback] = [undefined, encoding]
    if (!chunk.length) return write(chunk, encoding, callback)
    let written!: () => void
    lastWrites.set(stream, new Promise<void>((resolve) => (written = resolve)))
    return write(chunk, encoding, (error) => {
      written()
      callback?.(error)
    })
  }) as typeof stream.write
}

/**
 * exits once stdout and stderr took everything: process.exit drops what a pipe or socket has not taken yet. A pipe is ended; a socket
 * waits for its last write ({@link trackWrites}), since ending it shuts down writing for every process sharing it and the shell that ran
 * this command would die of SIGPIPE on its next write. A slow reader holds the exit as long as it reads, as for any program writing to it
 */
export async function exitFlushed(code: number): Promise<never> {
  const ended = (stream: NodeJS.WriteStream, fd: number) =>
    new Promise<void>((resolve) => {
      try {
        if (!isSocket(fd)) stream.end(() => resolve())
        else if (lastWrites.has(stream)) void lastWrites.get(stream)!.then(resolve)
        else if (stream.writableNeedDrain) stream.once("drain", () => resolve())
        else resolve()
      } catch {
        resolve()
      }
    })
  await Promise.all([ended(process.stdout, 1), ended(process.stderr, 2)])
  process.exit(code)
}

export function printTable(rows: string[][]): void {
  const widths = rows[0]!.map((_, column) => Math.max(...rows.map((row) => row[column]!.length)))
  for (const row of rows)
    process.stdout.write(
      `${row
        .map((cell, column) => cell.padEnd(widths[column]!))
        .join("  ")
        .trimEnd()}\n`,
    )
}

const DURATION_PART = /(\d+(?:\.\d+)?)(ms|s|m|h|d)/g
const DURATION_UNITS: Record<string, number> = { ms: 0.001, s: 1, m: 60, h: 3600, d: 86400 }

/** `90s`, `30m`, `1h30m`; a bare number is seconds. Whole seconds out, at least one. */
export function parseSeconds(text: string, flag: string): number {
  const trimmed = text.trim()
  let seconds: number
  if (/^\d+(?:\.\d+)?$/.test(trimmed)) seconds = Number(trimmed)
  else {
    seconds = 0
    let consumed = ""
    for (const match of trimmed.matchAll(DURATION_PART)) {
      seconds += Number(match[1]) * DURATION_UNITS[match[2]!]!
      consumed += match[0]
    }
    if (consumed !== trimmed || consumed === "") {
      throw new Error(`${flag} ${JSON.stringify(text)} is not a duration like 90s, 30m or 1h30m`)
    }
  }
  if (!(seconds > 0)) throw new Error(`${flag} must be more than zero`)
  return Math.max(1, Math.ceil(seconds))
}
