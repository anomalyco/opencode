import { Marked, Tokenizer, type MarkedExtension } from "marked"

export type MarkdownDialect = "standard" | "cjk-strong"

export function createMarkdownBase(dialect: MarkdownDialect = "standard") {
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

  return dialect === "cjk-strong" ? parser.use(cjkStrong) : parser
}

const cjkStrong: MarkedExtension = {
  tokenizer: {
    emStrong(src, maskedSrc, prevChar) {
      if (!src.startsWith("**") || prevChar === "*") return false

      // Marked has already masked escapes, links, and code spans. Match only a plain, same-line pair of double stars.
      const masked = maskedSrc.slice(-src.length)
      const match = /^\*\*[^*\r\n]*[、。！？；：，]\*\*(?=\p{Script=Han})/u.exec(masked)

      if (!match) return false

      // Change only the delimiter lookahead. Marked still validates the opener and parses the original text.
      const end = match[0].length
      const punctuation = end - 3

      const token = Tokenizer.prototype.emStrong.call(
        this,
        src,
        masked.slice(0, punctuation) + "a" + masked.slice(punctuation + 1),
        prevChar,
      )

      return token?.type === "strong" && token.raw.length === end ? token : false
    },
  },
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
