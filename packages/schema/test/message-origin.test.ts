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
      { type: "voice", label: "iPhone", transcript: "check the build" },
      { type: "external", label: "acme/app#1 on GitHub" },
      { type: "external", label: "acme/app#1 on GitHub", url: "https://github.com/acme/app/pull/1" },
    ] as const

    for (const origin of origins) expect(encode(decode(origin))).toStrictEqual(origin)
  })

  test("rejects unknown variants and blank required or optional text fields", () => {
    expect(() => decode({ type: "slack", label: "general" })).toThrow()
    expect(() => decode({ type: "external" })).toThrow()
    expect(() => decode({ type: "session", sessionID: "parent" })).toThrow()

    for (const blank of ["", "   ", "\t\n"]) {
      expect(() => decode({ type: "automation", automationID: blank })).toThrow()
      expect(() => decode({ type: "external", label: blank })).toThrow()
      expect(() => decode({ type: "voice", label: blank })).toThrow()
      expect(() => decode({ type: "voice", transcript: blank })).toThrow()
    }
  })

  test("parse reads only a valid origin value without legacy fallbacks", () => {
    const origin = { type: "automation", automationID: "aut_1", run: 2 } as const
    expect(MessageOrigin.parse(origin)).toEqual(origin)
    expect(MessageOrigin.parse(undefined)).toBeUndefined()
    expect(MessageOrigin.parse({ type: "unknown" })).toBeUndefined()
    expect(MessageOrigin.parse({ id: "aut_1", run: 2 })).toBeUndefined()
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
    expect(MessageOrigin.read({ automation: { id: "   " } })).toBeUndefined()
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

  test("only clean http and https URLs without credentials are safe to link", () => {
    expect(MessageOrigin.safeUrl("https://github.com/acme/app/pull/1")).toBe("https://github.com/acme/app/pull/1")
    expect(MessageOrigin.safeUrl("http://example.com")).toBe("http://example.com/")
    expect(MessageOrigin.safeUrl("  HTTPS://Example.COM/acme/app  ")).toBe("https://example.com/acme/app")

    for (const unsafe of [
      "javascript:alert(1)",
      "JavaScript:alert(1)",
      "file:///etc/passwd",
      "data:text/html,hello",
      "/relative/path",
      "http:foo",
      "https:bar",
      "https://user:pass@example.com/x",
      "https://user@example.com/x",
      "http:/\\evil.com",
      "https://example.com\\evil.com",
      "https://example.com/a b",
      "https://example.com/a\nb",
      "https://example.com/a\u0007b",
      "https://example.com/a\u007fb",
      "",
      "   ",
      "not a url",
      undefined,
    ])
      expect(MessageOrigin.safeUrl(unsafe)).toBeUndefined()
  })
})
