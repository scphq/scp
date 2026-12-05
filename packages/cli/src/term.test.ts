import { afterAll, beforeAll, describe, expect, test } from "bun:test"
import { spawn } from "node:child_process"
import { mkdtempSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join } from "node:path"

test("a command that exits right after printing a large result hands all of it to a pipe", async () => {
  const dir = mkdtempSync(join(tmpdir(), "swarm-exit-"))
  try {
    const script = join(dir, "print.ts")
    const output = new URL("./term.ts", import.meta.url).pathname
    writeFileSync(
      script,
      `import { exitFlushed } from ${JSON.stringify(output)}\nprocess.stdout.write("x".repeat(1_000_000) + "\\n")\nprocess.stderr.write("y".repeat(300_000))\nawait exitFlushed(3)\n`,
    )
    const child = Bun.spawn(["sh", "-c", `bun "$0" 2> "$0.err" | wc -c`, script], { stdout: "pipe" })
    const [out] = await Promise.all([new Response(child.stdout).text(), child.exited])
    expect(Number(out.trim().split("\n")[0])).toBe(1_000_001)
    expect((await Bun.file(`${script}.err`).text()).length).toBe(300_000)
  } finally {
    rmSync(dir, { recursive: true, force: true })
  }
})

describe("a slow reader gets all of a large result", () => {
  let dir: string
  let script: string
  beforeAll(() => {
    dir = mkdtempSync(join(tmpdir(), "swarm-slow-"))
    script = join(dir, "print.ts")
    const output = new URL("./term.ts", import.meta.url).pathname
    writeFileSync(
      script,
      `import * as term from ${JSON.stringify(output)}\nterm.trackWrites?.(process.stdout)\nterm.trackWrites?.(process.stderr)\nprocess.stdout.write(JSON.stringify({ rows: "x".repeat(3_000_000) }) + "\\n")\nawait term.exitFlushed(0)\n`,
    )
    writeFileSync(
      join(dir, "read.ts"),
      `let text = ""\nfor await (const chunk of Bun.stdin.stream()) {\n  text += new TextDecoder().decode(chunk)\n  await Bun.sleep(chunk.length / 256)\n}\nconsole.log(JSON.parse(text).rows.length)\n`,
    )
  })
  afterAll(() => rmSync(dir, { recursive: true, force: true }))

  test("through a pipe, past ten seconds in total", async () => {
    const child = Bun.spawn(["sh", "-c", `"$0" "$1" | "$0" "$2"`, process.execPath, script, join(dir, "read.ts")], { stdout: "pipe" })
    const [out] = await Promise.all([new Response(child.stdout).text(), child.exited])
    expect(out.trim()).toBe("3000000")
  }, 60_000)

  test("through a socket, as a harness's piped stdio", async () => {
    const child = spawn(process.execPath, [script], { stdio: ["ignore", "pipe", "ignore"] })
    const chunks: Buffer[] = []
    child.stdout.on("data", (chunk: Buffer) => {
      chunks.push(chunk)
      child.stdout.pause()
      setTimeout(() => child.stdout.resume(), 2)
    })
    await new Promise((resolve) => child.on("close", resolve))
    expect((JSON.parse(Buffer.concat(chunks).toString()) as { rows: string }).rows).toHaveLength(3_000_000)
  })
})
