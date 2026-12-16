import { afterEach, expect, test } from "bun:test"
import { MarkdownRenderable, SyntaxStyle, type MarkdownInlineHook } from "@opentui/core"
import { createTestRenderer } from "@opentui/core/testing"
import { inlineLatexText } from "./inline"
import { renderLatex } from "./render"

test.each([
  ["E=mc^2", "E = mc²"],
  ["\\frac{a}{b}", "a/b"],
  ["\\frac{1}{1+x}", "1/(1 + x)"],
  ["\\sqrt{x}", "√x"],
  ["\\sqrt[3]{x}", "∛x"],
  ["\\begin{pmatrix}a&b\\\\c&d\\end{pmatrix}", "(a, b; c, d)"],
  ["\\hat{x}", "x\u0302"],
  ["\\sum_{i=1}^{n} i^2", "∑ⁿᵢ₌₁ i²"],
  ["x_{ij}^{ab}", "xᵃᵇᵢⱼ"],
  ["x^{\\frac{1}{2}}", "x^(1/2)"],
  ["\\mathbb{R}^n", "ℝⁿ"],
  ["\\boxed{x}", "x"],
  ["\\boxed{\\frac{a}{b}}", "a/b"],
  ["\\alpha+\\beta", "α + β"],
])("renders %s on one row", (source, expected) => {
  expect(inlineLatexText(source)).toBe(expected)
})

test.each(["", " ", "\\frac{a}", "\\unknowncommand"])("leaves %p unrendered", (source) => {
  expect(inlineLatexText(source)).toBeUndefined()
})

test("keeps display math's letter scripts stacked", () => {
  expect(renderLatex("x^{ab}").height).toBe(2)
})

const renderers: Awaited<ReturnType<typeof createTestRenderer>>["renderer"][] = []

afterEach(async () => {
  await Promise.all(
    renderers.splice(0).map(async (renderer) => {
      renderer.destroy()
      await renderer.closed
    }),
  )
})

test("draws Markdown inline math in its line and leaves dollars that are not math", async () => {
  const output = await createTestRenderer({ width: 60, height: 6, remote: true })
  renderers.push(output.renderer)
  const syntaxStyle = SyntaxStyle.fromStyles({ default: { fg: "#ffffff" } }, output.renderer.nativeScene)
  const hook: MarkdownInlineHook = (spans) =>
    spans.map((span) => (span.math === undefined ? span : { ...span, text: inlineLatexText(span.math) ?? span.text }))
  const markdown = new MarkdownRenderable(output.renderer, {
    content: "Energy is $E=mc^2$ and \\(\\frac{a}{b}\\), not $5 or $10.",
    syntaxStyle,
    conceal: true,
    extensions: ["math"],
    inlineHook: hook,
  })
  output.renderer.root.add(markdown)
  await output.renderOnce()
  expect(output.captureCharFrame()).toContain("Energy is E = mc² and a/b, not $5 or $10.")
  syntaxStyle.destroy()
})
