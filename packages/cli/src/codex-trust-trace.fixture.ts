import { spawn } from "node:child_process"
import { appendFileSync } from "node:fs"
import { createInterface } from "node:readline"

const started = Date.now()
const bunStartup = Math.round(performance.now())
const [, , log, binary] = process.argv
const write = (at: number, event: string) => appendFileSync(log!, `${at} pid=${process.pid} ${event}\n`)

function record(event: string) {
  const now = Date.now()
  write(now, `${now - spawnAt}ms after spawn: ${event}`)
}

function trace(stream: NodeJS.ReadableStream, direction: "stdin" | "stdout") {
  createInterface({ input: stream }).on("line", (line) => {
    try {
      const { id, method } = JSON.parse(line)
      record(`${direction} ${JSON.stringify(direction === "stdin" ? { method } : { id, method })}`)
    } catch {
      record(`${direction} invalid JSON`)
    }
  })
}

write(started, `start app-server (Bun startup ${bunStartup}ms)`)
const spawnAt = Date.now()
write(spawnAt, `spawn codex (fixture ${spawnAt - started}ms, Bun start to spawn ${Math.round(performance.now())}ms)`)
// The probe kills this whole process group with SIGKILL, so only early exits can be recorded.
const child = spawn(binary!, ["app-server"])
child.on("error", (error) => record(`spawn error ${error.message}`))
child.stderr.setEncoding("utf8").on("data", (chunk: string) => record(`stderr ${JSON.stringify(chunk)}`))
child.stdin.on("error", (error) => record(`stdin error ${error.message}`))
child.once("exit", (code, signal) => record(`exit code=${code} signal=${signal}`))
child.on("close", (code) => {
  process.stdin.pause()
  process.exitCode = code ?? 1
})
trace(process.stdin, "stdin")
child.stdout.once("data", () => record("first stdout"))
trace(child.stdout, "stdout")
process.stdin.pipe(child.stdin)
child.stdout.pipe(process.stdout)
