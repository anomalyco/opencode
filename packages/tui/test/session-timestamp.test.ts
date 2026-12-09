import { expect, test } from "bun:test"
import { executionTimestamp, rangeTimestamp } from "../src/routes/session/timestamp"
import { Locale } from "../src/util/locale"

const now = new Date(2026, 11, 9, 22, 0, 0).getTime()
const start = new Date(2026, 11, 9, 21, 41, 7).getTime()
const end = start + 2_500

test("formats execution start and completion times", () => {
  expect(executionTimestamp({ created: start - 100, ran: start }, now)).toBe(Locale.clock(start, now))
  expect(executionTimestamp({ created: start - 100, ran: start, completed: end }, now)).toBe(
    `${Locale.clock(start, now)} → ${Locale.clock(end, now)}`,
  )
})

test("includes dates for executions from previous days and years", () => {
  const yesterday = new Date(2026, 11, 8, 21, 41, 7).getTime()
  const lastYear = new Date(2025, 11, 9, 21, 41, 7).getTime()
  expect(executionTimestamp({ created: yesterday, completed: yesterday + 1_000 }, now)).toBe(
    "12-08 21:41:07 → 12-08 21:41:08",
  )
  expect(executionTimestamp({ created: lastYear, completed: lastYear + 1_000 }, now)).toBe(
    "2025-12-09 21:41:07 → 2025-12-09 21:41:08",
  )
})

test("formats a group range only after every execution completes", () => {
  expect(rangeTimestamp([{ created: start, completed: end }], now)).toBe(
    `${Locale.clock(start, now)} → ${Locale.clock(end, now)}`,
  )
  expect(rangeTimestamp([{ created: start, completed: end }, { created: end + 1_000 }], now)).toBe(
    Locale.clock(start, now),
  )
  expect(rangeTimestamp([], now)).toBeUndefined()
})
