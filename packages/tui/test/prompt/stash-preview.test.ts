import { describe, expect, test } from "bun:test"
import { stashPreview } from "../../src/component/dialog-stash"

describe("stash preview", () => {
  test("uses the first line", () => {
    expect(stashPreview("Review payouts\nsecond line")).toBe("Review payouts")
  })

  test("skips leading empty and whitespace-only lines", () => {
    expect(stashPreview("\nReview payouts")).toBe("Review payouts")
    expect(stashPreview("    \nCheck the ledger")).toBe("Check the ledger")
    expect(stashPreview("\r\n  \t \r\n  Check the ledger  \r\n")).toBe("Check the ledger")
  })

  test("is empty for an all-blank prompt", () => {
    expect(stashPreview(" \n\t\n")).toBe("")
  })

  test("truncates the first nonblank line to 50 characters", () => {
    const preview = stashPreview(`\n${"a".repeat(60)}`)
    expect(preview.length).toBe(50)
  })
})
