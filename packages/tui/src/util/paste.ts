import { stripAnsiSequences } from "@opentui/core"

// OpenTUI's stripAnsiSequences treats a lone 8-bit C1 introducer (e.g. U+009F) as the start of an
// unterminated escape sequence and drops everything after it. In decoded paste text those are
// ordinary characters, so keep them and strip escape sequences only from the text around them.
export function stripPasteSequences(text: string) {
  return text.replace(/[^\u0080-\u009f]+/g, (segment) => stripAnsiSequences(segment))
}
