import { expect, test } from "bun:test"
import { clickOpensInApp } from "./link"

test("a click opens where the setting says, and a Shift click the other place", () => {
  expect(clickOpensInApp(true, undefined)).toBe(true)
  expect(clickOpensInApp(true, true)).toBe(false)
  expect(clickOpensInApp(false, undefined)).toBe(false)
  expect(clickOpensInApp(false, true)).toBe(true)
})
