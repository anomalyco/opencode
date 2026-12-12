import { describe, expect, test } from "bun:test"
import { isFreeLimitActive } from "./free-limit-panel"

describe("isFreeLimitActive", () => {
  const now = 1_000_000
  const future = now + 60_000

  test("stays hidden while the provider catalog is still loading", () => {
    expect(isFreeLimitActive({ resetAt: future, now, paid: undefined })).toBe(false)
  })

  test("shows when loaded with no paid provider and an unexpired reset", () => {
    expect(isFreeLimitActive({ resetAt: future, now, paid: false })).toBe(true)
  })

  test("stays hidden when a paid provider is connected", () => {
    expect(isFreeLimitActive({ resetAt: future, now, paid: true })).toBe(false)
  })

  test("stays hidden once the reset timestamp has passed or is absent", () => {
    expect(isFreeLimitActive({ resetAt: now, now, paid: false })).toBe(false)
    expect(isFreeLimitActive({ resetAt: null, now, paid: false })).toBe(false)
  })
})
