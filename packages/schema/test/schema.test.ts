import { expect, test } from "bun:test"
import { DateTime, Option, Schema } from "effect"
import { DateTimeUtcFromMillis } from "../src/schema.js"

const decode = Schema.decodeUnknownOption(DateTimeUtcFromMillis)

test("DateTimeUtcFromMillis decodes the full representable range", () => {
  expect(Option.map(decode(0), DateTime.toEpochMillis)).toEqual(Option.some(0))
  expect(Option.map(decode(8_640_000_000_000_000), DateTime.toEpochMillis)).toEqual(Option.some(8_640_000_000_000_000))
  expect(Option.map(decode(-8_640_000_000_000_000), DateTime.toEpochMillis)).toEqual(
    Option.some(-8_640_000_000_000_000),
  )
})

test("DateTimeUtcFromMillis rejects out-of-range millis as a schema issue", () => {
  expect(decode(8_640_000_000_000_001)).toEqual(Option.none())
  expect(decode(1e16)).toEqual(Option.none())
  expect(decode(-1e16)).toEqual(Option.none())
})
