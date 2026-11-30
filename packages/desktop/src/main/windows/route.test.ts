import { describe, expect, test } from "bun:test"
import { isAppRoute } from "./route"

describe("app route", () => {
  test("accepts the routes a tab opens", () => {
    expect(isAppRoute("/")).toBe(true)
    expect(isAppRoute("/server/bG9jYWw/session/ses_123")).toBe(true)
    expect(isAppRoute("/new-session?draftId=draft_1")).toBe(true)
    expect(isAppRoute("/settings")).toBe(true)
  })

  test("rejects anything a window would load instead", () => {
    expect(isAppRoute("")).toBe(false)
    expect(isAppRoute("https://example.com")).toBe(false)
    expect(isAppRoute("//example.com")).toBe(false)
    expect(isAppRoute("file:///etc/passwd")).toBe(false)
    expect(isAppRoute("/server/..\\..\\windows")).toBe(false)
    expect(isAppRoute("/session/ses_1\n")).toBe(false)
    expect(isAppRoute(`/${"a".repeat(2048)}`)).toBe(false)
  })
})
