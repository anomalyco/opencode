import { Marked, Tokenizer } from "marked"

// CommonMark closes `**` after punctuation only before whitespace or punctuation, which CJK text rarely has, so
// `**这是重点。**后面` would stay literal. Accept the delimiter when a CJK character touches it.
const cjk = /[\p{Script=Han}\p{Script=Hiragana}\p{Script=Katakana}\p{Script=Hangul}]/u

const cjkEmStrong = /(\*{1,2})(?!\*)(?=\S)[^]*?(?<=[^\s*])\1(?!\*)/y

export function createMarkdownBase() {
  return new Marked({
    tokenizer: {
      emStrong(src, maskedSrc, prevChar) {
        const token = Tokenizer.prototype.emStrong.call(this, src, maskedSrc, prevChar)

        if (token) return token

        // maskedSrc spans the whole paragraph; its tail lines up with src.
        cjkEmStrong.lastIndex = maskedSrc.length - src.length
        const match = cjkEmStrong.exec(maskedSrc)

        // Returning `false` would run the built-in tokenizer a second time.
        if (!match || !(cjk.test(prevChar ?? "") || cjk.test(src[match[0].length] ?? ""))) return

        const text = src.slice(match[1].length, match[0].length - match[1].length)

        return {
          type: match[1].length === 2 ? "strong" : "em",
          raw: src.slice(0, match[0].length),
          text,
          tokens: this.lexer.inlineTokens(text),
        }
      },
    },
    renderer: {
      link({ href, title, tokens }) {
        const titleAttr = title ? ` title="${title}"` : ""
        const text = this.parser.parseInline(tokens)

        // A fragment link points within the document, so it stays in the page.
        if (href.startsWith("#")) return `<a href="${href}"${titleAttr}>${text}</a>`

        return `<a href="${href}"${titleAttr} class="external-link" target="_blank" rel="noopener noreferrer">${text}</a>`
      },
    },
  })
}

let smallParser: Marked | undefined

export function parseSmallMarkdown(text: string) {
  // Any possible KaTeX delimiter stays on the worker, including escaped ones.
  // Dollar math needs a pair, so a lone price such as `$5` can stay on this path.
  if (text.length > 1024 || text.includes("\\(") || text.indexOf("$") !== text.lastIndexOf("$")) return

  // Ordinary prose does not need the block/inline lexer's cold regular expressions.
  // Keep every possible Markdown construct, autolink, and hard break on that lexer.
  if (
    /^[\p{L}\p{N} \t\r\n,.;:!?'"’“”()\-–—…$%]+$/u.test(text) &&
    !/(?:^|[\r\n])(?:[ \t]|\d|[-])| {2}(?:\r\n?|\n)|www\./.test(text)
  ) {
    return text
      .replace(/\r\n?/g, "\n")
      .replace(/^\n+|\n+$/g, "")
      .split(/\n{2,}/)
      .filter(Boolean)
      .map((paragraph) => `<p>${paragraph.replace(/["']/g, (value) => (value === '"' ? "&quot;" : "&#39;"))}</p>\n`)
      .join("")
  }

  const parser = (smallParser ??= createMarkdownBase())
  const paragraphs = text.replace(/\r\n?/g, "\n")

  // Inline formatting in ordinary paragraphs does not need the block lexer.
  // Any possible block opener, HTML, table, or reference definition stays on it.
  if (
    !/[<|]/.test(paragraphs) &&
    !/^(?:[ \t>\d\[\-=]|#{1,6}(?:[ \t]|$)|[`~]{3}|[+*](?:[ \t]|$)|(?:[*_][ \t]*){3,}$)/m.test(paragraphs)
  ) {
    return paragraphs
      .replace(/^\n+|\n+$/g, "")
      .split(/\n{2,}/)
      .filter(Boolean)
      .map((paragraph) => `<p>${parser.parseInline(paragraph, { async: false })}</p>\n`)
      .join("")
  }

  const tokens = parser.lexer(text)
  let worker = false
  parser.walkTokens(tokens, (token) => {
    if (token.type === "code" || token.type === "checkbox") worker = true
  })

  if (worker) return

  return parser.parser(tokens)
}
