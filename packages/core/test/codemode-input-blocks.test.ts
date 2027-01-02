import { describe, expect, test } from "bun:test"
import { CodeMode } from "@opencode/codemode"
import { CodeModeInputBlocks } from "@opencode/core/codemode/input-blocks"
import { CodeModeTool } from "@opencode/core/codemode/tool"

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
  const parsed = CodeModeInputBlocks.parse(
    ["// @input: script <<'EOF'", "cat <<EOF", "EOF", "echo done", "EOF"].join("\n"),
  )
  if (!parsed.ok) throw new Error("expected the blocks to parse")
  const hint =
    "Line 5 equals the tag of the input block opened at line 1; if the block ended early before line 5, pick a tag the text doesn't contain."

  test("puts the hint after the location and code frame, as the last line", () => {
    const compiled = CodeMode.compile(parsed.code)
    if (compiled.ok) throw new Error("expected a syntax error")
    expect(compiled.error.message).toContain("> 4 | echo done")
    expect(CodeModeInputBlocks.explain(parsed, compiled.error).message).toBe(`${compiled.error.message}\n${hint}`)
  })
})

describe("syntax error hints", () => {
  const hint = (code: string) => {
    const prepared = CodeModeTool.prepare(code)
    if (prepared.ok) throw new Error("expected a syntax error")
    return prepared.error.message.split("\n").at(-1)
  }

  test.each([
    [
      "a backtick closing a template literal",
      "const note = `run `ls` first`\nreturn note",
      "Text inside a template literal",
    ],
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
