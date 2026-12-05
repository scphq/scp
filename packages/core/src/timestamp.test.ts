import { expect, test } from "bun:test"
import { parseTimestamp } from "./protocol"

const at = Date.UTC(2025, 11, 5, 10)

test("a timestamp is an RFC 3339 date-time with a real date, seconds 00 to 59 and a fraction cut to milliseconds", () => {
  for (const [text, ms] of [
    ["2025-12-05T10:00:00Z", at],
    ["2025-12-05t10:00:00z", at],
    ["2025-12-05T10:00:00.5Z", at + 500],
    ["2025-12-05T10:00:00.123456789Z", at + 123],
    ["2025-12-05T12:30:00+02:30", at],
    ["2025-12-05T08:00:00-02:00", at],
    ["2024-02-29T00:00:00Z", Date.UTC(2024, 1, 29)],
    ["0001-01-01T00:00:00Z", -62135596800000],
  ] as const)
    expect(parseTimestamp(text)).toBe(ms)
  for (const text of [
    "2025-12-05",
    "2025-12-05T10:00:00",
    "2025-12-05 10:00:00Z",
    "2025-12-05T10:00Z",
    "2025-12-05T10:00:00.Z",
    "2025-12-05T10:00:60Z",
    "2025-12-05T24:00:00Z",
    "2025-02-29T00:00:00Z",
    "2025-13-01T00:00:00Z",
    "2025-12-00T00:00:00Z",
    "2025-12-05T10:00:00+0200",
    "2025-12-05T10:00:00+24:00",
    "Dec 5 2025 10:00:00 GMT",
    "yesterday",
    "",
    42,
    null,
  ])
    expect(parseTimestamp(text)).toBeNull()
})
