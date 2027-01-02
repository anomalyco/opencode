import { expect, test } from "bun:test"
import { executionRange, executionTimestamp, footerLabel } from "../src/routes/session/timestamp"
import { Locale } from "../src/util/locale"
import { stringWidth } from "../src/util/string-width"

const now = new Date(2026, 11, 9, 22, 0, 0).getTime()
const start = new Date(2026, 11, 9, 21, 41, 7).getTime()
const end = start + 2_500

test("starts at execution and collapses identical local clocks", () => {
  expect(executionTimestamp({ created: start - 60_000, ran: start }, Infinity, now)).toBe(Locale.clock(start, now))
  expect(executionTimestamp({ created: start, completed: end }, Infinity, now)).toBe(Locale.clock(start, now))
  expect(executionTimestamp({ created: start, completed: end + 60_000 }, Infinity, now)).toBe(
    `${Locale.time(start)} → ${Locale.time(end + 60_000)}`,
  )
})

test("shares the date within a day and preserves both dates across midnight", () => {
  const yesterday = new Date(2026, 11, 8, 21, 41, 7).getTime()
  const lastYear = new Date(2025, 11, 31, 23, 59).getTime()
  expect(executionTimestamp({ created: yesterday, completed: yesterday + 60_000 }, Infinity, now)).toBe(
    `${Locale.time(yesterday)} → ${Locale.clock(yesterday + 60_000, now)}`,
  )
  expect(executionTimestamp({ created: lastYear, completed: lastYear + 60_000 }, Infinity, now)).toBe(
    `${Locale.clock(lastYear, now)} → ${Locale.clock(lastYear + 60_000, now)}`,
  )
})

test("formats a group range only after every execution completes", () => {
  expect(executionRange([{ created: end, completed: end + 60_000 }, { created: start, completed: end }])).toEqual({
    created: start,
    completed: end + 60_000,
  })
  expect(executionRange([{ created: end }, { created: start, completed: end }])).toEqual({ created: start, completed: undefined })
  expect(executionRange([])).toBeUndefined()
})

test("counts only visible footer fields and keeps the interruption status", () => {
  const input = { agent: "Build", model: "", interrupted: true, timestamp: start }
  const label = ` · ${Locale.time(start)} · interrupted`
  expect(footerLabel({ ...input, width: 5 + stringWidth(label) })).toBe(label)
  expect(footerLabel({ ...input, width: 4 + stringWidth(label) })).toBe(" · interrupted")
})
