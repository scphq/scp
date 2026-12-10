import { expect, test } from "bun:test"
import { deadPid } from "./testing"

test("a dead fixture pid is one no process holds, this test's own included", () => {
  const pid = deadPid()
  expect(pid).not.toBe(process.pid)
  expect(() => process.kill(pid, 0)).toThrow(expect.objectContaining({ code: "ESRCH" }))
})
