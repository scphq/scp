import { describe, expect, test } from "bun:test"
import { jitterMs, ROLLOUT_DEFAULTS, rolloutNotice, rolloutStatus, rolloutUrl } from "./rollout"

describe("rollout", () => {
  test("a notice is clamped and needs an id", () => {
    expect(rolloutNotice({ id: "r1", wait_s: 99_999, poll_s: 0, jitter_s: -3 })).toEqual({ id: "r1", wait_s: 3600, poll_s: 1, jitter_s: 0 })
    expect(rolloutNotice({ wait_s: 5 })).toBeNull()
    expect(rolloutNotice({ id: "" })).toBeNull()
    expect(rolloutNotice({ id: "x".repeat(65) })).toBeNull()
    expect(rolloutNotice({ id: "r/1" })).toBeNull()
    expect(rolloutNotice({ id: "r2" })).toEqual({ ...ROLLOUT_DEFAULTS, id: "r2" })
  })

  test("a status needs a known state", () => {
    expect(rolloutStatus({ id: "r1", state: "updating", step: 2, steps: 3 })).toMatchObject({ id: "r1", state: "updating", step: 2, steps: 3 })
    expect(rolloutStatus({ state: "done" })).toBeNull()
    expect(rolloutStatus({ id: "é", state: "updating" })).toBeNull()
    expect(rolloutStatus({ id: "r1", state: "done", step: -1, steps: 2 ** 60 })).toEqual({ ...ROLLOUT_DEFAULTS, id: "r1", state: "done" })
    expect(rolloutStatus({ id: "r1", state: "paused" })).toBeNull()
    expect(rolloutStatus([])).toBeNull()
  })

  test("the status url follows the origin and jitter stays in its window", () => {
    expect(rolloutUrl("https://hub.example/x")).toBe("https://hub.example/v1/rollout")
    expect(jitterMs(10, 0)).toBe(0)
    expect(jitterMs(10, 0.5)).toBe(5000)
    expect(jitterMs(-1, 0.5)).toBe(0)
  })
})
