import { expect, test } from "bun:test"
import { older } from "../src/service-version"

test("older orders releases and nothing else", () => {
  const releases = ["1.18.35", "2.4.5", "2.4.10", "2.10.0"]
  for (const [i, a] of releases.entries()) {
    for (const [j, b] of releases.entries()) expect(older(a, b)).toBe(i < j)
    for (const other of ["local", "", "2.4", "0.0.0-dev-1413", "0.0.0-beta-19507"]) {
      expect(older(a, other)).toBe(false)
      expect(older(other, a)).toBe(false)
    }
  }
  expect(older("2.4.5-next.1", "2.4.5")).toBe(false)
  expect(older("2.4.4", "2.4.5-next.1")).toBe(true)
})

test("older orders dev builds numerically", () => {
  expect(older("0.0.0-dev-9", "0.0.0-dev-10")).toBe(true)
  expect(older("0.0.0-dev-1.2", "0.0.0-dev-1.10")).toBe(true)
  expect(older("0.0.0-dev-10", "0.0.0-dev-9")).toBe(false)
  expect(older("0.0.0-dev-1.10", "0.0.0-dev-1.2")).toBe(false)
  expect(older("0.0.0-dev-1", "0.0.0-dev-1.1")).toBe(true)
})
