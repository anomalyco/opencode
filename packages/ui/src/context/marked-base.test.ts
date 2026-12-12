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
  ["**这是重点。**后面接文字", "<strong>这是重点。</strong>后面接文字"],
  [
    "前面**重点！**后面，**再说一句。**然后结束",
    "前面<strong>重点！</strong>后面，<strong>再说一句。</strong>然后结束",
  ],
  ["**警告：**不可撤销**，请确认。**", "<strong>警告：<strong>不可撤销</strong>，请确认。</strong>"],
  ["**提示：**必填**。**然后", "<strong>提示：<strong>必填</strong>。</strong>然后"],
  ["**注意：**打开**设置**，然后继续。", "<strong>注意：</strong>打开<strong>设置</strong>，然后继续。"],
  ["**第一。**然后**", "<strong>第一。</strong>然后**"],
  ["**第一。**然后**第二。**继续", "<strong>第一。</strong>然后<strong>第二。</strong>继续"],
  ["**这是 *重点*。**后面", "<strong>这是 <em>重点</em>。</strong>后面"],
  ["**他说“好。”**然后", "<strong>他说“好。”</strong>然后"],
  ["**提示：**请**「确认」**后继续", "<strong>提示：</strong>请<strong>「确认」</strong>后继续"],
  ["**详见（附录）**然后继续", "<strong>详见（附录）</strong>然后继续"],
  ["**跨行\n重点。**然后", "<strong>跨行\n重点。</strong>然后"],
  ["**注意 `a*b`。**后面接文字", "<strong>注意 <code>a*b</code>。</strong>后面接文字"],
  ["** 不是加粗。**然后", "** 不是加粗。**然后"],
  ["**不要跨段\n\n结束。**然后", "**不要跨段</p>\n<p>结束。**然后"],
  ["**这是重点。** 后面接文字", "<strong>这是重点。</strong> 后面接文字"],
  ["**这是重点。**next", "**这是重点。**next"],
  ["*这是重点。*后面接文字", "*这是重点。*后面接文字"],
  ["`**这是重点。**后面接文字`", "<code>**这是重点。**后面接文字</code>"],
  ["\\*\\*这是重点。**后面接文字", "**这是重点。**后面接文字"],
  ["**句中 `代码。**后面`", "**句中 <code>代码。**后面</code>"],
])("limits the CJK strong delimiter exception: %s", (text, html) => {
  expect(parseSmallMarkdown(text, "cjk-strong")).toBe(`<p>${html}</p>\n`)
})

test("uses CommonMark strong delimiters by default", () => {
  expect(parseSmallMarkdown("**这是重点。**后面接文字")).toBe("<p>**这是重点。**后面接文字</p>\n")
})
