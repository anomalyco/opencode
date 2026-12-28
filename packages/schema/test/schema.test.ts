import { expect, test } from "bun:test"
import { DateTime, Option, Schema } from "effect"
import { DateTimeUtcFromMillis } from "../src/schema.js"

test("DateTimeUtcFromMillis rejects timestamps outside the DateTime range", () => {
  const decode = Schema.decodeUnknownOption(DateTimeUtcFromMillis)

  for (const value of [0, Date.now(), 8_640_000_000_000_000, -8_640_000_000_000_000]) {
    const result = decode(value)
    expect(Option.isSome(result)).toBe(true)
    if (Option.isSome(result)) expect(DateTime.toEpochMillis(result.value)).toBe(value)
  }

  for (const value of [8_640_000_000_000_001, 1e16, -1e16, Infinity, -Infinity, NaN, "not-a-number"])
    expect(Option.isNone(decode(value))).toBe(true)
})
