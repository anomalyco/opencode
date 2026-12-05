import { describe, expect, test } from "bun:test"
import { AutomationCode } from "@opencode/core/automation/code"

describe("AutomationCode.body", () => {
  test("calls a function's source with the run's input", () => {
    expect(AutomationCode.body("async (input) => input.runs")).toBe("return await (async (input) => input.runs)(input)")
  })

  test("keeps a program as it is", () => {
    expect(AutomationCode.body("if (runs < 2) return\nreturn { done: true }")).toBe("if (runs < 2) return\nreturn { done: true }")
  })
})
