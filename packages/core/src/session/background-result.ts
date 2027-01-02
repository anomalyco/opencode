export * as BackgroundResult from "./background-result.js"

export function render(attributes: string, body: string) {
  // Replace raw NUL bytes with U+2400 (same UTF-16 length) so background shell/job output cannot trigger provider 400s.
  const text = `<background-result ${attributes}>\n${body}\n</background-result>`
  return text.includes("\0") ? text.replaceAll("\0", "␀") : text
}
