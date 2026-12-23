export { withoutParentSpan } from "@opencode/util/observability/tracing"

import { MACHINE_FILE_TICKET_QUERY } from "@opencode/protocol/groups/machine"
import { UrlParams } from "effect/http"
import { AUTH_TOKEN_QUERY } from "./middleware/authorization"

/**
 * Query parameters redacted wherever Effect logs or traces a request's URL: its defaults, plus the credentials this
 * server takes in a URL (Basic credentials for links that cannot set a header, and connect and file tickets).
 */
export const REDACTED_URL_PARAMS = [
  ...UrlParams.CurrentRedactedNames.defaultValue(),
  AUTH_TOKEN_QUERY,
  MACHINE_FILE_TICKET_QUERY,
]

// The pairing code is a path segment, so query redaction misses it. Matches wherever the segment sits, so failed
// variants of the link (a trailing slash, a prefix) are redacted as well.
const PAIRING_CODE_SEGMENT = /(\/auth\/connect\/)[^/?#]+/i

/** The request URL with any pairing code in its path replaced, for logs. */
export function redactPairingCode(url: string) {
  return url.replace(PAIRING_CODE_SEGMENT, "$1<redacted>")
}

/** Whether a request URL's path carries a pairing code, so its server span (which records the path) is skipped. */
export function hasPairingCode(url: string) {
  return PAIRING_CODE_SEGMENT.test(url)
}
