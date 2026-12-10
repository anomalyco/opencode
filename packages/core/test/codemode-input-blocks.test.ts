import { describe, expect, test } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { CodeModeInputBlocks } from "@opencode/core/codemode/input-blocks"
import { CodeModeTool } from "@opencode/core/codemode/tool"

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
    expect(CodeModeInputBlocks.explain(parsed, { kind: "ParseError", message: "SyntaxError: Unexpected token" }).message).toBe(
      `SyntaxError: Unexpected token. ${hint}`,
    )
  })
})

describe("syntax error hints", () => {
  const hint = (code: string) => {
    const prepared = CodeModeTool.prepare(code)
    if (prepared.ok) throw new Error("expected a syntax error")
    return prepared.error.message.split("\n").at(-1)
  }

  test.each([
    ["a backtick closing a template literal", "const note = `run `ls` first`\nreturn note", "Text inside a template literal"],
    ["`${` inside a template literal", "const cmd = `echo ${x:-0}`", "Text inside a template literal"],
    ["a quote mark closing a string", 'const cmd = "echo "done""', "Text inside a quoted string"],
    ["a half-quoted JSON key", 'await tools.shell({ command": "ls" })', "Object keys are JavaScript, not JSON"],
    ["a type annotation", "const out: string[] = []", "This is TypeScript syntax"],
    ["an `as` cast", "const n = JSON.parse(text) as number", "This is TypeScript syntax"],
  ])("%s", (_, code, expected) => {
    expect(hint(code)).toStartWith(expected)
  })

  test.each([
    ["a plain bracket mistake", "const a = [1, 2\nreturn a"],
    ["backticks in a string or comment before the error", "const s = 'a`b' // `\nconst a = [1, 2\nreturn a"],
  ])("adds no hint to %s", (_, code) => {
    const prepared = CodeModeTool.prepare(code)
    const compiled = CodeMode.compile(code)
    if (prepared.ok || compiled.ok) throw new Error("expected a syntax error")
    expect(prepared.error).toEqual(compiled.error)
  })
})