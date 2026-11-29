import { describe, expect, test } from "bun:test"
import { Schema } from "effect"
import { MessageOrigin } from "../src/message-origin.js"
import { SessionID } from "../src/session-id.js"

const encode = Schema.encodeSync(MessageOrigin.Origin)
const decode = Schema.decodeUnknownSync(MessageOrigin.Origin)

describe("MessageOrigin", () => {
  test("round-trips every variant and omits absent fields", () => {
    const origins = [
      { type: "session", sessionID: SessionID.make("ses_parent") },
      { type: "automation", automationID: "aut_1" },
      { type: "automation", automationID: "aut_1", run: 3 },
      { type: "voice" },
      { type: "voice", label: "Kit", transcript: "check the build" },
      { type: "external", label: "acme/app#1 on GitHub" },
      { type: "external", label: "acme/app#1 on GitHub", url: "https://github.com/acme/app/pull/1" },
    ] as const

    for (const origin of origins) expect(encode(decode(origin))).toStrictEqual(origin)
  })

  test("rejects a variant it does not know", () => {
    expect(() => decode({ type: "slack", label: "general" })).toThrow()
    expect(() => decode({ type: "external" })).toThrow()
    expect(() => decode({ type: "session", sessionID: "parent" })).toThrow()
  })

  test("reads an origin from metadata", () => {
    const origin = { type: "automation", automationID: "aut_1", run: 2 } as const
    expect(MessageOrigin.read({ origin })).toEqual(origin)
    expect(MessageOrigin.read({ origin, others: true })).toEqual(origin)
  })

  test("reads rows written before origins existed from the legacy automation marker", () => {
    expect(MessageOrigin.read({ automation: { id: "aut_1", name: "build", run: 4, dueAt: 1, late: false } })).toEqual({
      type: "automation",
      automationID: "aut_1",
      run: 4,
    })
    expect(MessageOrigin.read({ automation: { id: "aut_1" } })).toEqual({ type: "automation", automationID: "aut_1" })
  })

  test("prefers a current origin over the legacy marker", () => {
    expect(MessageOrigin.read({ origin: { type: "voice" }, automation: { id: "aut_1", run: 1 } })).toEqual({
      type: "voice",
    })
  })

  test("reads malformed metadata as no origin rather than throwing", () => {
    expect(MessageOrigin.read(undefined)).toBeUndefined()
    expect(MessageOrigin.read({})).toBeUndefined()
    expect(MessageOrigin.read({ origin: 5 })).toBeUndefined()
    expect(MessageOrigin.read({ origin: { type: "unknown" } })).toBeUndefined()
    expect(MessageOrigin.read({ origin: { type: "session", sessionID: "parent" } })).toBeUndefined()
    expect(MessageOrigin.read({ automation: "build" })).toBeUndefined()
    expect(MessageOrigin.read({ automation: { name: "build" } })).toBeUndefined()
  })

  test("only http and https URLs are safe to link", () => {
    expect(MessageOrigin.safeUrl("https://github.com/acme/app/pull/1")).toBe("https://github.com/acme/app/pull/1")
    expect(MessageOrigin.safeUrl("http://example.com")).toBe("http://example.com")
    for (const unsafe of [
      "javascript:alert(1)",
      "JavaScript:alert(1)",
      "file:///etc/passwd",
      "data:text/html,hello",
      "/relative/path",
      "",
      "not a url",
      undefined,
    ])
      expect(MessageOrigin.safeUrl(unsafe)).toBeUndefined()
  })
})
