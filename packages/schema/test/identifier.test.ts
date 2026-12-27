import { describe, expect, test } from "bun:test"
import { Identifier } from "../src/identifier.js"

describe("Identifier", () => {
  for (const descending of [false, true]) {
    test(`keeps ${descending ? "descending" : "ascending"} order when one millisecond mints more than 4096 IDs`, () => {
      const timestamp = 1_800_000_000_000 + (descending ? 10 : 0)
      const ids = [
        ...Array.from({ length: 5000 }, () => Identifier.create(descending, timestamp)),
        Identifier.create(descending, timestamp + 1),
        Identifier.create(descending, timestamp + 1),
        Identifier.create(descending, timestamp + 2),
      ].map((id) => id.slice(0, 12))
      const sorted = ids.toSorted()
      expect(new Set(ids).size).toBe(ids.length)
      expect(ids).toEqual(descending ? sorted.toReversed() : sorted)
    })
  }

  test("encodes an explicit earlier timestamp as that timestamp", () => {
    Identifier.create(false, 1_900_000_000_000)
    expect(Identifier.create(false, 1_000).slice(0, 12)).toBe((1_000n * 0x1000n + 1n).toString(16).padStart(12, "0"))
  })
})
