import { expect, test } from "bun:test"
import { executionTimestamp, rangeTimestamp } from "../src/routes/session/timestamp"
import { Locale } from "../src/util/locale"

const start = new Date(2026, 10, 6, 21, 41, 7).getTime()
const end = start + 2_500

test("formats execution start and completion times", () => {
  expect(executionTimestamp({ created: start - 100, ran: start })).toBe(Locale.clock(start))
  expect(executionTimestamp({ created: start - 100, ran: start, completed: end })).toBe(
    `${Locale.clock(start)} → ${Locale.clock(end)}`,
  )
})

test("formats a group range only after every execution completes", () => {
  expect(rangeTimestamp([{ created: start, completed: end }])).toBe(`${Locale.clock(start)} → ${Locale.clock(end)}`)
  expect(rangeTimestamp([{ created: start, completed: end }, { created: end + 1_000 }])).toBe(Locale.clock(start))
  expect(rangeTimestamp([])).toBeUndefined()
})
