import { expect, test } from "bun:test"
import { Schema } from "effect"
import { EventSubscribeQuery } from "../src/groups/event.js"
import { MessageViewQuery, SessionMessagesQuery } from "../src/groups/message.js"

test("event focus query distinguishes omission, empty and comma-separated IDs", () => {
  const decode = Schema.decodeUnknownSync(EventSubscribeQuery)
  expect(decode({})).toEqual({})
  expect(decode({ focusSessionIDs: "" })).toEqual({ focusSessionIDs: "" })
  expect(decode({ focusSessionIDs: "ses_a,ses_b" })).toEqual({ focusSessionIDs: "ses_a,ses_b" })
  for (const focusSessionIDs of ["invalid", "ses_a,invalid", "ses_a,"])
    expect(() => decode({ focusSessionIDs })).toThrow()
})

test("message views are optional, shared by list and get, and reject unknown modes", () => {
  for (const query of [MessageViewQuery, SessionMessagesQuery]) {
    const decode = Schema.decodeUnknownSync(query)
    expect(decode({})).toEqual({})
    expect(decode({ view: "full" })).toEqual({ view: "full" })
    expect(decode({ view: "display" })).toEqual({ view: "display" })
    expect(() => decode({ view: "unknown" })).toThrow()
  }
})
