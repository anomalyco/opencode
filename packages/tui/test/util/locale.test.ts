import { expect, test } from "bun:test"
import { Locale } from "../../src/util/locale"

test("truncates text from the right by terminal width", () => {
  expect(Locale.truncateWidth("abcdefgh", 5)).toBe("abcd…")
  expect(Locale.truncateWidth("ab界cd", 5)).toBe("ab界…")
  expect(Locale.truncateWidth("abcdefgh", 1)).toBe("…")
  expect(Locale.truncateWidth("abcdefgh", 0)).toBe("")
})

test("takes whole graphemes within terminal width", () => {
  expect(Locale.takeWidth("ab界cd", 4)).toBe("ab界")
  expect(Locale.graphemes("a👨‍👩‍👧‍👦b")).toEqual(["a", "👨‍👩‍👧‍👦", "b"])
})

test("formats local timestamps with adaptive dates", () => {
  const now = new Date(2026, 11, 9, 22, 0, 0).getTime()
  const today = new Date(2026, 11, 9, 21, 41, 7).getTime()
  const yesterday = new Date(2026, 11, 8, 21, 41, 7).getTime()
  const lastYear = new Date(2025, 11, 9, 21, 41, 7).getTime()
  expect(Locale.time(today)).toBe(new Date(today).toLocaleTimeString(undefined, { timeStyle: "short" }))
  expect(Locale.date(today, now)).toBeUndefined()
  expect(Locale.clock(today, now)).toBe(Locale.time(today))
  expect(Locale.date(yesterday, now)).toBe(
    new Date(yesterday).toLocaleDateString(undefined, { month: "numeric", day: "numeric" }),
  )
  expect(Locale.clock(yesterday, now)).toBe(`${Locale.time(yesterday)} · ${Locale.date(yesterday, now)}`)
  expect(Locale.date(lastYear, now)).toBe(
    new Date(lastYear).toLocaleDateString(undefined, { year: "numeric", month: "numeric", day: "numeric" }),
  )
  expect(Locale.clock(lastYear, now)).toBe(`${Locale.time(lastYear)} · ${Locale.date(lastYear, now)}`)
  expect(Locale.clock(new Date(2026, 0, 1, 0, 0, 0).getTime(), new Date(2026, 0, 1, 12, 0, 0).getTime())).toBe(
    Locale.time(new Date(2026, 0, 1, 0, 0, 0).getTime()),
  )
})

test("rolls the compact form over at the rounding boundary", () => {
  expect(Locale.number(999949)).toBe("999.9K")
  expect(Locale.number(999950)).toBe("1.0M")
  expect(Locale.number(1000000)).toBe("1.0M")
})

test("truncates text in the middle without overflowing small widths", () => {
  expect(Locale.truncateMiddle("abcdefghij", 0)).toBe("")
  expect(Locale.truncateMiddle("abcdefghij", 1)).toBe("…")
  expect(Locale.truncateMiddle("abcdefghij", 2)).toBe("a…")
  expect(Locale.truncateMiddle("abcdefghij", 3)).toBe("a…j")
  expect(Locale.truncateMiddle("abcdefghij", 4)).toBe("ab…j")
  expect(Locale.truncateMiddle("abcdefghij", 9)).toBe("abcd…ghij")
  expect(Locale.truncateMiddle("abcd", 4)).toBe("abcd")
  expect(Locale.truncateMiddle("abcd", 10)).toBe("abcd")
  expect(Locale.truncateMiddle("a", 1)).toBe("a")
})
