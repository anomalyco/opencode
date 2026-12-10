import { describe, expect, test } from "bun:test"
import { CodeModeErrorHint } from "@opencode/core/codemode/error-hint"

describe("CodeModeErrorHint.forMessage", () => {
  test("names input blocks for an unknown `inputs`", () => {
    expect(
      CodeModeErrorHint.forMessage("ReferenceError: Unknown identifier 'inputs'.\n    at <program>:1:8"),
    ).toContain("// @input:")
  })

  test("names Node and web globals the runtime lacks", () => {
    expect(CodeModeErrorHint.forMessage("ReferenceError: Unknown identifier 'process'.")).toContain(
      "Node or web global",
    )
  })

  test("names an escaped template literal for a shell-style variable", () => {
    expect(CodeModeErrorHint.forMessage("ReferenceError: Unknown identifier 'PIPESTATUS'.")).toContain(
      "`\\${PIPESTATUS}`",
    )
  })

  test("names a host global a top-level declaration shadows", () => {
    expect(CodeModeErrorHint.forMessage("Cannot declare top-level 'path' because it is a host global.")).toContain(
      "`path` is a built-in global",
    )
  })

  test("adds nothing for an ordinary typo or another error", () => {
    expect(CodeModeErrorHint.forMessage("ReferenceError: Unknown identifier 'resutl'.")).toBeUndefined()
    expect(CodeModeErrorHint.forMessage("TypeError: x is not a function")).toBeUndefined()
  })
})
