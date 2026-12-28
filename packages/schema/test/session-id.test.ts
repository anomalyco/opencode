import { expect, test } from "bun:test"
import { Option, Schema } from "effect"
import { SessionID } from "../src/session-id.js"

const decode = Schema.decodeUnknownOption(SessionID)

test("SessionID accepts generated and fixture IDs", () => {
  for (const value of [SessionID.create(), "ses_abc123", "ses_test", "ses_aut_abc123_1"])
    expect(Option.isSome(decode(value))).toBe(true)
})

test("SessionID rejects IDs with whitespace, control characters, or non-ID characters", () => {
  for (const value of [
    "",
    "ses",
    "session_1",
    "ses_abc\nses_abc",
    "ses_abc\n",
    "ses_abc def",
    "ses_abc/def",
    "ses_abc?x",
    "ses_abc%0A",
  ])
    expect(Option.isNone(decode(value))).toBe(true)
})
