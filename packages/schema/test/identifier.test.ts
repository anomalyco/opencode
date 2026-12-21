import { expect, test } from "bun:test"
import { Identifier } from "../src/identifier.js"

test("IDs stay ordered past the per-millisecond counter limit", () => {
  const timestamp = 1_700_000_000_000
  const ids = Array.from({ length: 5000 }, () => Identifier.create(false, timestamp))
  expect([...ids].sort()).toEqual(ids)
  expect(new Set(ids).size).toBe(ids.length)
})

test("descending IDs stay ordered past the per-millisecond counter limit", () => {
  const timestamp = 1_700_000_100_000
  const ids = Array.from({ length: 5000 }, () => Identifier.create(true, timestamp))
  expect([...ids].sort()).toEqual([...ids].reverse())
  expect(new Set(ids).size).toBe(ids.length)
})
