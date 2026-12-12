import { Marked, Tokenizer, type MarkedExtension } from "marked"

export type MarkdownDialect = "standard" | "cjk-strong"

type MarkdownMask = (src: string, masked: string) => string

export function createMarkdownBase(dialect: MarkdownDialect = "standard", maskMath?: MarkdownMask) {
  const parser = new Marked({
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

  return dialect === "cjk-strong" ? parser.use(cjkStrong(maskMath)) : parser
}

const openingQuote = /^[“‘（【《「『]/u

const closingBoundary = /^[、。！？；：，”’）】》」』]\*\*\p{Script=Han}/u

const cjkStrong = (maskMath?: MarkdownMask): MarkedExtension => ({
  tokenizer: {
    emStrong(src, maskedSrc, prevChar) {
      if (!src.startsWith("**") || src[2] === "*" || prevChar === "*") return false

      // Marked masks escapes, links and code. The worker also knows which stars belong to a formula.
      const tail = maskedSrc.slice(-src.length)
      const masked = maskMath ? maskMath(src, tail) : tail
      const end = cjkStrongEnd(masked)

      if (!end) return false

      // Treat the candidate as end of input, so Marked still pairs inner emphasis on the original text.
      const quoted = prevChar && /\p{Script=Han}/u.test(prevChar) && openingQuote.test(src.slice(2))

      const token = Tokenizer.prototype.emStrong.call(
        this,
        src.slice(0, end),
        masked.slice(0, end),
        quoted ? "" : prevChar,
      )

      return token?.type === "strong" && token.raw.length === end ? token : false
    },
  },
})

function cjkStrongEnd(masked: string) {
  const close = masked.indexOf("**", 2)

  if (close < 0 || !closingBoundary.test(masked.slice(close - 1))) return
  const end = close + 2
  const next = masked.indexOf("**", end)

  // In **注意：**打开**设置** the next pair opens a new span. In **警告：**不可撤销**，请确认。**
  // it can only close an inner span. Keep that pair intact and check the outer boundary instead.
  if (next < 0) return end
  const after = masked.slice(next + 2)

  if (openingQuote.test(after) || !/^[\s\p{P}\p{S}]/u.test(after) || /[\s\p{P}\p{S}]$/u.test(masked.slice(end, next)))
    return end
  const outer = masked.indexOf("**", next + 2)

  if (outer < 0) return end

  if (closingBoundary.test(masked.slice(outer - 1))) return outer + 2
}

const smallParsers: Partial<Record<MarkdownDialect, Marked>> = {}

export function parseSmallMarkdown(text: string, dialect: MarkdownDialect = "standard") {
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

  const parser = (smallParsers[dialect] ??= createMarkdownBase(dialect))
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
