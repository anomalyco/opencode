import { expect, test } from "bun:test"
import { duration } from "./duration"

test("rolls seconds over to minutes at the rounding boundary", () => {
  expect(duration(59949)).toBe("59.9s")
  expect(duration(59950)).toBe("1m 0s")
  expect(duration(59999)).toBe("1m 0s")
  expect(duration(60000)).toBe("1m 0s")
})

test("formats each range compactly", () => {
  expect(duration(850)).toBe("850ms")
  expect(duration(12400)).toBe("12.4s")
  expect(duration(185000)).toBe("3m 5s")
  expect(duration(7800000)).toBe("2h 10m")
  expect(duration(100800000)).toBe("1d 4h")
})
