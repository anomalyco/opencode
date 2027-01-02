import { expect, test } from "bun:test"
import { duration } from "./duration.js"

test("formats milliseconds below one second", () => {
  expect(duration(0)).toBe("0ms")
  expect(duration(999)).toBe("999ms")
})

test("formats sub-minute durations in tenths without rounding up to a minute", () => {
  expect(duration(1000)).toBe("1.0s")
  expect(duration(12499)).toBe("12.4s")
  expect(duration(59949)).toBe("59.9s")
  expect(duration(59950)).toBe("59.9s")
  expect(duration(59999)).toBe("59.9s")
})

test("rolls over to the minute format at one minute", () => {
  expect(duration(60000)).toBe("1m 0s")
  expect(duration(3599999)).toBe("59m 59s")
})

test("formats hour and day ranges", () => {
  expect(duration(3600000)).toBe("1h 0m")
  expect(duration(86399999)).toBe("23h 59m")
  expect(duration(86400000)).toBe("1d 0h")
})
