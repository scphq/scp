import { expect, test } from "bun:test"
import { BROKER_STOPPING, RelayError } from "@scp-dev/core"
import { channelRetryMs } from "./server"

test("a refused claim backs the channel poll off up to five minutes; other failures keep their pause", () => {
  const refused = new RelayError("unauthorized", "grant refused: grant invalid")
  expect([0, 1, 2, 3].map((n) => channelRetryMs(refused, n))).toEqual([5000, 10_000, 20_000, 40_000])
  expect(channelRetryMs(refused, 10)).toBe(300_000)
  expect(channelRetryMs(refused, 10_000)).toBe(300_000)
  expect(channelRetryMs(new RelayError("unavailable", "down"), 10)).toBe(5000)
  expect(channelRetryMs(new Error("socket closed"), 10)).toBe(1000)
})

test("a stopping broker's refusal pauses the channel poll as a lost connection does, however often it comes", () => {
  const stopping = new RelayError("unauthorized", BROKER_STOPPING)
  expect([0, 1, 10].map((n) => channelRetryMs(stopping, n))).toEqual([1000, 1000, 1000])
  expect(channelRetryMs(new RelayError("unavailable", BROKER_STOPPING), 0)).toBe(5000)
})
