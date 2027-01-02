import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { SessionID } from "../src/session-id.js"

describe("SessionID", () => {
  const isSessionID = Schema.is(SessionID)

  test("accepts generated ses_ identifiers", () => {
    expect(isSessionID(SessionID.create())).toBe(true)
    expect(isSessionID("ses_abc123")).toBe(true)
  })

  test("rejects IDs with whitespace, control characters, or URL delimiters", () => {
    for (const invalid of [
      "ses_A\nses_A",
      "ses_a ses_a",
      "ses_a\tses_a",
      "ses_a\rses_a",
      "ses_a/ses_a",
      "ses_a?ses_a",
      "ses_a#ses_a",
      "ses_a%0Ases_a",
      "ses",
      "ses_",
      "placeholder",
    ]) {
      expect(isSessionID(invalid)).toBe(false)
      expect(() => Schema.decodeUnknownSync(SessionID)(invalid)).toThrow()
    }
  })
})
