import { describe, expect, test } from "bun:test"
import { executeCallPreview } from "../../src/codemode/tool"

describe("Code Mode child result preview", () => {
  test("keeps success, falsy values and failure, not interruptions", () => {
    const budget = { resultChars: 0 }
    expect(executeCallPreview({ status: "success", value: { n: 0 } }, budget)).toEqual({ output: '{"n":0}' })
    expect(executeCallPreview({ status: "success", value: "" }, budget)).toEqual({ output: "" })
    expect(executeCallPreview({ status: "success", value: false }, budget)).toEqual({ output: "false" })
    expect(executeCallPreview({ status: "success", value: 0 }, budget)).toEqual({ output: "0" })
    expect(executeCallPreview({ status: "success", value: null }, budget)).toEqual({ output: "null" })
    expect(executeCallPreview({ status: "success", value: undefined }, budget)).toEqual({ output: "undefined" })
    expect(executeCallPreview({ status: "failure", error: new Error("failed") }, budget)).toEqual({ output: "failed" })
    expect(executeCallPreview({ status: "interrupted" }, budget)).toEqual({})
  })

  test("caps each result and the shared budget", () => {
    const budget = { resultChars: 0 }
    const result = { status: "success", value: "x".repeat(20_000) } as const
    for (let i = 0; i < 16; i++) {
      expect(executeCallPreview(result, budget)).toEqual({ output: "x".repeat(16_000), outputTruncated: true })
    }
    expect(budget.resultChars).toBe(256_000)
    expect(executeCallPreview(result, budget)).toEqual({ outputTruncated: true })
  })

  test("does not split a surrogate pair", () => {
    const budget = { resultChars: 255_999 }
    expect(executeCallPreview({ status: "success", value: "😀" }, budget)).toEqual({
      output: "",
      outputTruncated: true,
    })
    expect(budget.resultChars).toBe(255_999)
  })

  test("keeps exact-limit results and only uses the remaining shared budget", () => {
    const budget = { resultChars: 239_998 }
    expect(executeCallPreview({ status: "success", value: "x".repeat(16_000) }, budget)).toEqual({
      output: "x".repeat(16_000),
    })
    expect(executeCallPreview({ status: "success", value: { value: 1 } }, budget)).toEqual({
      output: '{"',
      outputTruncated: true,
    })
    expect(budget.resultChars).toBe(256_000)
  })

  test("does not fail the call or consume the budget for an unserializable result", () => {
    const value: { self?: unknown } = {}
    value.self = value
    const budget = { resultChars: 0 }
    expect(executeCallPreview({ status: "success", value }, budget)).toEqual({ outputTruncated: true })
    expect(budget.resultChars).toBe(0)
    expect(executeCallPreview({ status: "success", value: "next" }, budget)).toEqual({ output: "next" })
  })
})
