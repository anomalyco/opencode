import { describe, expect, test } from "bun:test"
import { CodeModeInputBlocks } from "@opencode/core/codemode/input-blocks"

describe("CodeModeInputBlocks.parse", () => {
  test("ignores trailing spaces and tabs on closing tags and collisions", () => {
    const parsed = CodeModeInputBlocks.parse(
      ["// @input: body <<'END'", "hello", "END  \t", "return inputs.body"].join("\n"),
    )
    expect(parsed.ok).toBe(true)
    if (parsed.ok) expect(parsed.inputs).toEqual({ body: "hello" })

    const collided = CodeModeInputBlocks.parse(
      ["// @input: script <<'EOF'", "cat <<EOF", "EOF", "echo done", "EOF \t"].join("\n"),
    )
    expect(collided.ok).toBe(true)
    if (collided.ok) expect(collided.collision).toEqual({ line: 5, opener: 1 })
  })

  test("does not treat a commented tag as a closer and hints when the block is unclosed", () => {
    const withRealCloser = CodeModeInputBlocks.parse(
      ["// @input: body <<'END'", "const x = 1", "// END", "END", "return inputs.body"].join("\n"),
    )
    expect(withRealCloser.ok).toBe(true)
    if (withRealCloser.ok) expect(withRealCloser.inputs).toEqual({ body: "const x = 1\n// END" })

    for (const tag of ["END", "EOF"]) {
      const unclosed = CodeModeInputBlocks.parse(
        [`// @input: body <<'${tag}'`, "hello", `// ${tag}`, "return inputs.body"].join("\n"),
      )
      expect(unclosed.ok).toBe(false)
      if (!unclosed.ok) {
        expect(unclosed.error.message).toBe(
          `SyntaxError: input block "body" has no closing ${tag} line (line 3 is a comment; close with a line of just ${tag}, not a comment)\n    at <program>:1:1`,
        )
      }
    }
  })

  test("rejects unclosed input blocks after code starts, including commented closers", () => {
    const unclosed = CodeModeInputBlocks.parse(
      ["const x = 1", "// @input: note <<'EOF'", "hello", "return x"].join("\n"),
    )
    expect(unclosed.ok).toBe(false)
    if (!unclosed.ok) {
      expect(unclosed.error.message).toBe(
        'SyntaxError: input block "note" has no closing EOF line\n    at <program>:2:1',
      )
    }

    const commented = CodeModeInputBlocks.parse(
      ["const x = 1", "// @input: note <<'EOF'", "hello", "// EOF", "return x"].join("\n"),
    )
    expect(commented.ok).toBe(false)
    if (!commented.ok) {
      expect(commented.error.message).toBe(
        'SyntaxError: input block "note" has no closing EOF line (line 4 is a comment; close with a line of just EOF, not a comment)\n    at <program>:2:1',
      )
    }
  })

  test("ignores unmatched openers inside multi-line template literals and block comments", () => {
    const inTemplate = CodeModeInputBlocks.parse(["const s = `", "// @input: note <<'EOF'", "`", "return s"].join("\n"))
    expect(inTemplate.ok).toBe(true)
    if (inTemplate.ok) expect(inTemplate.inputs).toBeUndefined()

    const inComment = CodeModeInputBlocks.parse(["/*", "// @input: note <<'EOF'", "*/", "return 1"].join("\n"))
    expect(inComment.ok).toBe(true)
    if (inComment.ok) expect(inComment.inputs).toBeUndefined()
  })

  test("keeps complete blocks inside template literals and block comments as text", () => {
    const block = ["// @input: note <<'EOF'", "hello", "EOF"]
    for (const wrapped of [
      ["const s = `", ...block, "`"],
      ["/*", ...block, "*/"],
      ["const s = `${items.map((item) => `", ...block, "${item}`)}`"],
    ]) {
      expect(CodeModeInputBlocks.parse(wrapped.join("\n"))).toEqual({
        ok: true,
        code: wrapped.join("\n"),
        inputs: undefined,
        collision: undefined,
      })
      // A real block after it is still a block, even with the same name.
      expect(CodeModeInputBlocks.parse([...wrapped, ...block].join("\n"))).toMatchObject({
        ok: true,
        code: [...wrapped, "", "", ""].join("\n"),
        inputs: { note: "hello" },
      })
    }
  })

  test("extracts inputs after a regex statement following an if condition", () => {
    for (const line of [
      "if (ok) /`/.test(s)",
      "if (ready(x)) /* check */ /`/.test(s)",
      "if\n  (ok) /`/.test(s)",
      "if (\n  ok\n) /`/.test(s)",
    ]) {
      const source = [line, "// @input: note <<EOF", "hello", "EOF", "return inputs.note"]
      expect(CodeModeInputBlocks.parse(source.join("\n"))).toMatchObject({
        ok: true,
        code: [line, "", "", "", "return inputs.note"].join("\n"),
        inputs: { note: "hello" },
      })
    }
  })

  test("keeps a template used as a divisor after a call or grouped expression", () => {
    for (const value of ["size(n)", "obj.if(n)", "(n + 1)"]) {
      const source = [value + " / `a/b", "// @input: note <<EOF", "hello", "EOF", "`.length"].join("\n")
      expect(CodeModeInputBlocks.parse(source)).toMatchObject({ ok: true, code: source, inputs: undefined })
    }
  })

  test("still extracts blocks after code that only looks like it opens a template or comment", () => {
    for (const line of [
      "const r = /`/",
      "const r = /[/`]/g",
      "const parts = text.split(/\\/*`/)",
      "const half = (a + b) / 2, s = `x` // `",
      "const s = `${`src/*`}`",
      'const s = `${ok ? "`" : { a: 1 }.a}`',
      "function f() {",
    ]) {
      expect(CodeModeInputBlocks.parse([line, "// @input: note <<'EOF'", "hello", "EOF"].join("\n"))).toMatchObject({
        ok: true,
        inputs: { note: "hello" },
      })
    }
  })
})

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
