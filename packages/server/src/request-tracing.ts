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
