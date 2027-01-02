export { withoutParentSpan } from "@opencode/util/observability/tracing"

import { DEVICE_DIRECT_BULK_QUERY, DEVICE_FILE_TICKET_QUERY } from "@opencode/protocol/groups/device"
import { Effect, Tracer } from "effect"
import { UrlParams } from "effect/http"
import { ServerAuth } from "./auth"
import { AUTH_TOKEN_QUERY } from "./middleware/authorization"

/**
 * Query parameters redacted wherever Effect logs or traces a request's URL: its defaults, plus the credentials this
 * server takes in a URL (Basic credentials for links that cannot set a header, and connect and file tickets).
 */
export const REDACTED_URL_PARAMS = Array.from(
  new Set([
    ...UrlParams.CurrentRedactedNames.defaultValue(),
    AUTH_TOKEN_QUERY,
    DEVICE_FILE_TICKET_QUERY,
    DEVICE_DIRECT_BULK_QUERY,
  ]),
)

/** Redacts both sensitive query parameters and `/auth/connect/*` pairing codes in URLs before logging or tracing. */
export function redactRequestUrl(
  url: string,
  redactedNames: ReadonlyArray<string | RegExp> = REDACTED_URL_PARAMS,
): string {
  return ServerAuth.redactPairingUrl(UrlParams.redactUrl(url, redactedNames))
}

const PAIRING_SPAN_URL_ATTRS = new Set(["url.path", "url.full", "http.url"])

/** Wraps the active tracer so `/auth/connect/*` codes are redacted on span URL attributes before export. */
export function withRedactedPairingSpans<A, E, R>(effect: Effect.Effect<A, E, R>): Effect.Effect<A, E, R> {
  return Effect.updateService(effect, Tracer.Tracer, (inner) =>
    Tracer.make({
      span(options) {
        const span = inner.span(options)
        const originalAttribute = span.attribute.bind(span)
        span.attribute = (key: string, value: unknown) =>
          originalAttribute(
            key,
            PAIRING_SPAN_URL_ATTRS.has(key) && typeof value === "string"
              ? ServerAuth.redactPairingUrl(value)
              : value,
          )
        return span
      },
      context: inner.context,
    }),
  )
}