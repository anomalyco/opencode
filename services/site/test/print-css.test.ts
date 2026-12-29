import { expect, test } from "bun:test"
import path from "node:path"

const src = path.join(import.meta.dir, "../src")

// Safari 18 (WebKit 20621) drops nested style rules under @media print when it prints, though they
// match in print emulation: the legal pages printed in the screen layout, over a thousand pages.
// Print rules are flat, or sit in a sheet that is print-only by its media attribute (legal-print.css).
test("no style rule is nested under @media print", async () => {
  const files = [...new Bun.Glob("**/*.css").scanSync(src)].filter((file) => !file.startsWith("docs/content/"))
  expect(files.length).toBeGreaterThan(20)
  const nested = (
    await Promise.all(
      files.map(async (file) =>
        nestedPrintRules(await Bun.file(path.join(src, file)).text()).map((at) => `${file}: ${at}`),
      ),
    )
  ).flat()
  expect(nested).toEqual([])
})

test("the nested-print check finds what Safari drops", () => {
  expect(nestedPrintRules("@media print { .a { color: red } }")).toEqual([])
  expect(nestedPrintRules("@media print { .a { .b { color: red } } }")).toEqual([".b"])
  expect(nestedPrintRules(".a { @media print { display: none } }")).toEqual(["@media print"])
  expect(nestedPrintRules(".a { @media (max-height: 1px) { .b { color: red } } }")).toEqual([])
})

/** The preludes of style rules nested in a style rule under a print media query, and of print media queries in a style rule. */
function nestedPrintRules(css: string) {
  const text = css.replace(/\/\*[\s\S]*?\*\//g, "").replace(/"(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'/g, '""')
  const stack: string[] = []
  const found: string[] = []
  let start = 0
  for (let index = 0; index < text.length; index++) {
    const char = text[index]
    if (char === ";") start = index + 1
    if (char === "}") {
      stack.pop()
      start = index + 1
    }
    if (char !== "{") continue
    const prelude = text.slice(start, index).trim()
    start = index + 1
    const style = (item: string) => !item.startsWith("@")
    const print = (item: string) => /^@media\b.*\bprint\b/.test(item)
    if (style(prelude) && stack.some(print) && stack.some(style)) found.push(prelude)
    if (print(prelude) && stack.some(style)) found.push(prelude)
    stack.push(prelude)
  }
  return found
}
