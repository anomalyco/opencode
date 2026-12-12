/**
 * Rules for the custom headers a connection saves. The form applies them to explain a row, and the request path applies
 * them so a stored or plugin-written entry can never make `fetch` throw or quietly behave differently per surface.
 *
 * Browsers silently drop several request headers (and throw on some values) while a native client may send them, so both
 * are rejected here instead of letting one saved connection act differently on the web and in the desktop app.
 */

export type RequestHeader = { readonly name: string; readonly value: string }

export type HeaderProblem = "name-missing" | "name-invalid" | "name-forbidden" | "value-invalid" | "duplicate"

// RFC 9110 field-name: one or more tchar.
const namePattern = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/

// Field values are visible ASCII, HTAB and obs-text; anything else is a control character or needs encoding.
const valuePattern = /^[\t\x20-\x7e\x80-\xff]*$/

// The Fetch standard's forbidden request-header names, which a browser refuses to send.
const forbidden = new Set([
  "accept-charset",
  "accept-encoding",
  "access-control-request-headers",
  "access-control-request-method",
  "connection",
  "content-length",
  "cookie",
  "cookie2",
  "date",
  "dnt",
  "expect",
  "host",
  "keep-alive",
  "origin",
  "referer",
  "set-cookie",
  "te",
  "trailer",
  "transfer-encoding",
  "upgrade",
  "via",
])

/** One problem per header row, aligned with the input. `undefined` means the row is valid or blank. */
export function headerProblems(headers: readonly RequestHeader[]): (HeaderProblem | undefined)[] {
  const seen = new Set<string>()

  return headers.map((header) => {
    const name = header.name.trim()

    // A row with neither part is just an unused input; one with a value and no name cannot be sent.
    if (!name) return header.value.trim() ? "name-missing" : undefined

    if (!namePattern.test(name)) return "name-invalid"

    if (isForbiddenName(name)) return "name-forbidden"

    if (!valuePattern.test(header.value.trim())) return "value-invalid"

    const key = name.toLowerCase()

    if (seen.has(key)) return "duplicate"

    seen.add(key)

    return undefined
  })
}

/**
 * The headers a request can actually send: trimmed, without blank or unsendable rows, and deduplicated
 * case-insensitively (the last entry wins). Plain entries, because `new Headers` merges object keys that differ only in
 * case instead of replacing one.
 */
export function requestHeaders(headers: readonly RequestHeader[] | undefined): [string, string][] {
  const entries = new Map<string, [string, string]>()

  for (const header of headers ?? []) {
    const name = header.name.trim()
    const value = header.value.trim()

    if (!name || !namePattern.test(name) || isForbiddenName(name) || !valuePattern.test(value)) continue

    entries.set(name.toLowerCase(), [name, value])
  }

  return [...entries.values()]
}

function isForbiddenName(name: string) {
  const lower = name.toLowerCase()

  return forbidden.has(lower) || lower.startsWith("proxy-") || lower.startsWith("sec-")
}
