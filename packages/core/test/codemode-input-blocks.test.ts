import { describe, expect, test } from "bun:test"
import { CodeModeInputBlocks } from "@opencode/core/codemode/input-blocks"

describe("CodeModeInputBlocks.explain", () => {
  const parsed = CodeModeInputBlocks.parse(["// @input: script <<'EOF'", "cat <<EOF", "EOF", "echo done", "EOF"].join("\n"))
  if (!parsed.ok) throw new Error("expected the blocks to parse")
  const hint =
    "Line 5 equals the tag of the input block opened at line 1; if the block ended early before line 5, pick a tag the text doesn't contain."

  test("puts the hint before the stack line a syntax error ends with", () => {
    expect(
      CodeModeInputBlocks.explain(parsed, {
        kind: "ParseError",
        message: "SyntaxError: Unexpected token. Code must be plain JavaScript written as a program body.\n    at <program>:4:6",
        location: { line: 4, column: 6 },
      }).message,
    ).toBe(
      `SyntaxError: Unexpected token. Code must be plain JavaScript written as a program body. ${hint}\n    at <program>:4:6`,
    )
  })

  test("appends the hint to a message with no stack line", () => {
    expect(
      CodeModeInputBlocks.explain(parsed, {
        kind: "ParseError",
        message: "SyntaxError: Unexpected token (line 4, col 6)",
      }).message,
    ).toBe(`SyntaxError: Unexpected token (line 4, col 6). ${hint}`)
  })
})
