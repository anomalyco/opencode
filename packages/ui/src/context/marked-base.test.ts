import { expect, test } from "bun:test"
import { createMarkdownBase, parseSmallMarkdown } from "./marked-base"

test.each([
  "Plain response.",
  "The grade cost $0.5664, and the original run is preserved.",
  "The issue is fixed: all 13 queries succeeded.",
  "Completion is 100%…",
  "https://example.com",
  "Plain response.   ",
  "Plain response.\t",
  "\nPlain response.\n",
  "\u00a0Plain response.\u00a0",
  "A paragraph\r---",
  "A paragraph  \rwith a hard break.",
  "We can—Code Mode would be useful.\n\nI’ll enable the read-only tools.",
  "A paragraph\nwith a soft break.",
  "A paragraph\r\n\r\nAnother paragraph.",
  "A paragraph\n\n\nAnother paragraph.\n",
  "Quotes: \"yes\" and 'no'.",
  "She said \"yes\" and 'no'.",
  "日本語の文章。",
  "Простой текст.",
  "١. العربية",
  "Hello & goodbye <world>.",
  "A paragraph  \nwith a hard break.",
  "Title\n---",
  "- A list\n- Another item",
  "1. A list\n2. Another item",
  "www.example.com",
  "Bold **text** and `code`.",
  "**Done.** The judge made **13 evidence queries**.",
  "The tool is `candidate_evidence`.\n\nIt can query messages.",
  "***Strong emphasis*** and _emphasis_.",
  "A [link](https://example.com) and ![image](./image.png).",
  "A reference [link][id].\n\n[id]: https://example.com",
  "A paragraph\n# Heading",
  "### Heading",
  "####### Paragraph",
  "***",
  "_ _ _",
  "**",
  "*",
  "+ Item",
  "> Quote",
  "A paragraph\n---",
  "A paragraph\n===",
  "a | b\n--- | ---\nc | d",
  "<div>HTML</div>",
  "A paragraph\n    with indentation.",
  "~~Struck~~ text and www.example.com.",
  "A **bold\nsoft break**.",
  "An escaped \\*asterisk\\*.",
  "    indented code",
  "\n    indented code",
  "   ",
])("preserves the Markdown parser's meaning for %j", (text) => {
  const expected = createMarkdownBase().parse(text, { async: false })

  if (text.includes("indented code")) {
    expect(parseSmallMarkdown(text)).toBeUndefined()

    return
  }

  expect(parseSmallMarkdown(text)).toBe(expected)
})

test("keeps code blocks, math, and large messages on the worker path", () => {
  expect(parseSmallMarkdown("```ts\nconst value = 1\n```")).toBeUndefined()
  expect(parseSmallMarkdown("~~~ts\nconst value = 1\n~~~")).toBeUndefined()
  expect(parseSmallMarkdown("\\(x + y\\)")).toBeUndefined()
  expect(parseSmallMarkdown("$$x + y$$")).toBeUndefined()
  expect(parseSmallMarkdown("a".repeat(1025))).toBeUndefined()
})

test.each([
  ["**这是重点。**后面接文字", "<p><strong>这是重点。</strong>后面接文字</p>\n"],
  ["前面**「重点」**后面", "<p>前面<strong>「重点」</strong>后面</p>\n"],
  ["*强调。*后面", "<p><em>强调。</em>后面</p>\n"],
  ["日本語**「強調」**です", "<p>日本語<strong>「強調」</strong>です</p>\n"],
  ["한국어**'강조'**입니다", "<p>한국어<strong>&#39;강조&#39;</strong>입니다</p>\n"],
  ["a **bold.**中 b", "<p>a <strong>bold.</strong>中 b</p>\n"],
  ["`**x。**中`", "<p><code>**x。**中</code></p>\n"],
  ["**bold.**after", "<p>**bold.**after</p>\n"],
  ["a ** b ** c", "<p>a ** b ** c</p>\n"],
  ["**未闭合。后面", "<p>**未闭合。后面</p>\n"],
])("handles emphasis next to CJK text in %j", (text, html) => {
  expect(createMarkdownBase().parse(text, { async: false })).toBe(html)
  expect(parseSmallMarkdown(text) ?? html).toBe(html)
})
