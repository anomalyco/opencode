import { expect, test } from "bun:test"
import { relativeAge, relativeTime } from "./relative-time"

const created = 1_735_689_600_000

const minute = 60_000

const day = 24 * 60 * minute

test("rounds down to the largest whole unit under a week", () => {
  expect(relativeTime(created, created + 59_999)).toEqual({ unit: "now" })
  expect(relativeTime(created, created + 2 * minute + 59_999)).toEqual({ unit: "minute", count: 2 })
  expect(relativeTime(created, created + 90 * minute)).toEqual({ unit: "hour", count: 1 })
  expect(relativeTime(created, created + 3 * day)).toEqual({ unit: "day", count: 3 })
})

test("falls back to the date after a week and treats clock skew as now", () => {
  expect(relativeTime(created, created + 7 * day)).toEqual({ unit: "date" })
  expect(relativeTime(created, created - minute)).toEqual({ unit: "now" })
})

test("relativeAge covers weeks, months, and years without falling back to a date", () => {
  expect(relativeAge(created, created - minute)).toEqual({ unit: "now" })
  expect(relativeAge(created, created + 59_999)).toEqual({ unit: "now" })
  expect(relativeAge(created, created + 5 * minute)).toEqual({ unit: "minute", count: 5 })
  expect(relativeAge(created, created + 2 * 60 * minute)).toEqual({ unit: "hour", count: 2 })
  expect(relativeAge(created, created + 6 * day)).toEqual({ unit: "day", count: 6 })
  expect(relativeAge(created, created + 14 * day)).toEqual({ unit: "week", count: 2 })
  expect(relativeAge(created, created + 90 * day)).toEqual({ unit: "month", count: 3 })
  expect(relativeAge(created, created + 364 * day)).toEqual({ unit: "month", count: 11 })
  expect(relativeAge(created, created + 365 * day)).toEqual({ unit: "year", count: 1 })
})
