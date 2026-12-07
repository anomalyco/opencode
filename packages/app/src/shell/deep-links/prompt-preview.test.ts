import { describe, expect, test } from "bun:test"
import { promptPreview } from "./prompt-preview"

const session = (prompt: string | undefined) => ({ type: "new-session", directory: "/repo", prompt }) as const

describe("deep link prompt preview", () => {
  test("shows nothing for a link that opens a project", () => {
    expect(promptPreview({ type: "open-project", directory: "/repo" })).toBeUndefined()
  })

  test("shows nothing when the link carries no prompt", () => {
    expect(promptPreview(session(undefined))).toBeUndefined()
    expect(promptPreview(session(""))).toBeUndefined()
    expect(promptPreview(session("  \n\t "))).toBeUndefined()
    expect(promptPreview(session("\u202e\u200f"))).toBeUndefined()
  })

  test("trims the prompt's surrounding whitespace", () => {
    expect(promptPreview(session("  fix the build\nand run the tests  "))).toBe("fix the build\nand run the tests")
  })

  test("cuts a prompt longer than the preview", () => {
    expect(promptPreview(session("a".repeat(5_000)))).toBe(`${"a".repeat(240)}…`)
  })

  test("cuts at a whitespace boundary without leaving it before the ellipsis", () => {
    expect(promptPreview(session(`${"a".repeat(239)} ${"b".repeat(100)}`))).toBe(`${"a".repeat(239)}…`)
  })

  test("keeps a prompt outside the basic plane whole instead of cutting an emoji in half", () => {
    expect(promptPreview(session("a" + "😀".repeat(2_000)))).toBe(`a${"😀".repeat(239)}…`)
  })

  test("cuts a prompt to four lines, so blank lines can't hide the rest", () => {
    expect(promptPreview(session("one\ntwo\nthree\nfour\nfive"))).toBe("one\ntwo\nthree\nfour…")
    expect(promptPreview(session("fix typo\n\n\n\nmore"))).toBe("fix typo…")
  })

  test("drops the invisible characters that would reorder the preview", () => {
    expect(promptPreview(session("fix \u202ethe build"))).toBe("fix the build")
  })
})
