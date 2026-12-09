/** `[\w.+-]` (ASCII `\w`): a character an address's local part may hold. */
function isLocalChar(code: number): boolean {
  return (
    (code >= 97 && code <= 122) || // a-z
    (code >= 65 && code <= 90) || // A-Z
    (code >= 48 && code <= 57) || // 0-9
    code === 95 || // _
    code === 46 || // .
    code === 43 || // +
    code === 45 // -
  )
}

const AT = 64
const DOMAIN = /@[\w-]+(?:\.[\w-]+)+/y

/**
 * `text.replace(/[\w.+-]+@[\w-]+(?:\.[\w-]+)+/g, replacement)`, in linear time.
 *
 * The regex retries every character of a local-part run as a new start, and
 * each retry rescans to the run's end before failing, so a long run with no
 * address (base64, minified code, a dotted identifier) is quadratic: 40k
 * characters took 0.7-1.6 s, and the prompt classifier's
 * `normalizeTemplateText` froze `backend` for 15 s on one turn (12-07). Every
 * start inside a run ends at the same character, so when the first start
 * fails the rest of the run fails too; this scan skips it. Matches, including
 * one that begins mid-run right after the previous match, are the regex's.
 */
export function maskEmails(text: string, replacement: string): string {
  let out = ''
  let copied = 0
  let i = 0
  while (i < text.length) {
    if (!isLocalChar(text.charCodeAt(i))) {
      i++
      continue
    }
    let end = i + 1
    while (end < text.length && isLocalChar(text.charCodeAt(end))) end++
    if (text.charCodeAt(end) === AT) {
      DOMAIN.lastIndex = end
      if (DOMAIN.test(text)) {
        out += text.slice(copied, i) + replacement
        copied = i = DOMAIN.lastIndex
        continue
      }
    }
    i = end
  }
  return copied === 0 ? text : out + text.slice(copied)
}
