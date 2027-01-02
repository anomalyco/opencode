import type { LanguageRegistration } from "shiki"

// Blood (https://blood-lang.org) has no published TextMate grammar, so this is the one its own site
// highlights with (keywords, types, calls, strings, numbers), as a grammar for rehype-shiki.ts.
export const blood: LanguageRegistration = {
  name: "blood",
  scopeName: "source.blood",
  repository: {},
  patterns: [
    { name: "comment.line.double-slash.blood", match: "//.*$" },
    {
      name: "string.quoted.double.blood",
      begin: '"',
      end: '"|$',
      patterns: [{ name: "constant.character.escape.blood", match: "\\\\." }],
    },
    {
      name: "constant.numeric.blood",
      match: "\\b(?:0x[\\da-f_]+|\\d[\\d_]*(?:\\.\\d+)?)(?:[iu](?:8|16|32|64)|f32|f64)?\\b",
    },
    {
      name: "keyword.control.blood",
      match:
        "(?<!\\.)\\b(?:namespace|pub|fn|struct|enum|const|type|where|test|let|loop|while|if|else|match|continue|break|return|requires|ensures|view|mut|move|self|Self|for|in|is|as|linear|trait|impl|service|layer|extern|needs|fails|fail|try|catch|provide|assert|suspends|defer|errdefer|scope|fork|race|from)\\b(?!\\s*:)",
    },
    { name: "constant.language.blood", match: "\\b(?:true|false)\\b" },
    { name: "support.type.blood", match: "\\b(?:[iu](?:8|16|32|64)|f32|f64|bool|str|[A-Z]\\w*)\\b" },
    { name: "entity.name.function.blood", match: "\\b[a-z_]\\w*(?=\\s*\\()" },
  ],
}
