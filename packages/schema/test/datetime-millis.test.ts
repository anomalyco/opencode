import { expect, test } from "bun:test"
import { Schema } from "effect"
import { DateTimeUtcFromMillis } from "../src/schema.js"

const decode = Schema.decodeUnknownOption(DateTimeUtcFromMillis)

test("decodes timestamps inside the DateTime range", () => {
  expect(decode(0)._tag).toBe("Some")
  expect(decode(8640000000000000)._tag).toBe("Some")
  expect(decode(-8640000000000000)._tag).toBe("Some")
})

test("rejects out-of-range millis as a schema issue instead of dying", () => {
  expect(decode(8640000000000001)._tag).toBe("None")
  expect(decode(-8640000000000001)._tag).toBe("None")
  expect(decode(Number.MAX_SAFE_INTEGER)._tag).toBe("None")
})
