import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { Model } from "../src/model.js"
import { Provider } from "../src/provider.js"

// WHY: A1 fixes settings.compactionThreshold as a positive safe integer in input tokens.
// Both settings structs end in an open record, so without an explicit schema field any
// value (0, "20%", true) would silently pass as a provider option.
const decodeProvider = Schema.decodeUnknownSync(Provider.Settings)
const decodeModel = Schema.decodeUnknownSync(Model.Settings)

describe("compactionThreshold contract (A1)", () => {
  test("accepts a positive integer of input tokens on provider and model", () => {
    expect(decodeProvider({ compactionThreshold: 250_000 })).toEqual({ compactionThreshold: 250_000 })
    expect(decodeModel({ compactionThreshold: 170_000 })).toEqual({ compactionThreshold: 170_000 })
  })

  test("rejects every non-positive, fractional, non-numeric or unsafe value", () => {
    for (const value of [
      0, // A1: 0 is not positive
      -1, // A1: negative
      1.5, // A1: fraction
      Number.NaN, // A1: not a token count
      Number.POSITIVE_INFINITY, // A1: not a finite budget
      2 ** 53, // A1: unsafe integer
      "250000", // A1: string, even if numeric-looking
      "20%", // A1: percent belongs to the global buffer, not this field
      true, // A1: boolean
      null, // A1: null
    ]) {
      expect(() => decodeProvider({ compactionThreshold: value })).toThrow()
      expect(() => decodeModel({ compactionThreshold: value })).toThrow()
    }
  })

  test("keeps the summary/native compaction union intact next to the threshold", () => {
    // WHY: plan section 03 - a bare threshold must never change the compaction method.
    expect(decodeProvider({ compaction: { type: "native" }, compactionThreshold: 1_000 })).toEqual({
      compaction: { type: "native" },
      compactionThreshold: 1_000,
    })
  })

  test("omits an undefined threshold when encoded", () => {
    expect(Schema.encodeSync(Provider.Settings)({ compactionThreshold: undefined })).toEqual({})
  })
})
