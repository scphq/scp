import { expect, test } from "bun:test";
import { wholeSecondBefore } from "./clock";

test.each([
  ["2026-01-01T01:59:59.999Z", "2025-12-31T23:59:59.000Z"],
  ["2026-01-01T02:00:00.000Z", "2026-01-01T00:00:00.000Z"],
] as const)("wholeSecondBefore reads the clock once starting at %s", (start, expected) => {
  let now = Date.parse(start);
  const at = wholeSecondBefore(2 * 3_600_000, () => now++);
  expect(at % 1000).toBe(0);
  expect(at).toBe(Date.parse(expected));
  expect(now).toBe(Date.parse(start) + 1);
});
