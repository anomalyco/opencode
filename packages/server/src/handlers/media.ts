import { Database } from "@opencode/core/database/database"
import { SessionBlob } from "@opencode/core/session/blob"
import { FileNotFoundError, ForbiddenError, InvalidRequestError } from "@opencode/protocol/errors"
import { MEDIA_TICKET_HEADER, MEDIA_TICKET_HEADER_VALUE } from "@opencode/protocol/groups/media"
import { Clock, Effect } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { ServerAuth } from "../auth"
import { ContentHeaders } from "../content-headers"
import { CorsConfig, isAllowedRequestOrigin } from "../cors"
import { requestRef } from "../location"
import { parseMediaTicketUrl } from "../media-ticket"

const INLINE_IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"])
const CACHE_CONTROL = "private, max-age=31536000, immutable"

/** `media.get` in the `server.experimental` group; serves only blobs a message or inbox item still references. */
export const makeMediaGet = Effect.gen(function* () {
  const { db } = yield* Database.Service
  return (hash: string, request: HttpServerRequest.HttpServerRequest) =>
    Effect.gen(function* () {
      const path = `/api/experimental/media/${hash}`
      const blob = yield* SessionBlob.read(db, hash)
      if (!blob) return yield* new FileNotFoundError({ path, message: `Media blob not found: ${hash}` })
      const etag = `"${hash}"`
      const inline = INLINE_IMAGE_MIMES.has(blob.mime)
      const headers = {
        "cache-control": CACHE_CONTROL,
        etag,
        "content-disposition": ContentHeaders.disposition(""),
        "content-security-policy": ContentHeaders.CONTENT_SECURITY_POLICY,
        "referrer-policy": "no-referrer",
        "x-content-type-options": "nosniff",
      }
      if (matchesIfNoneMatch(request.headers["if-none-match"], etag))
        return HttpServerResponse.empty({ status: 304, headers })
      return HttpServerResponse.uint8Array(blob.data, {
        status: 200,
        contentType: inline ? blob.mime : "application/octet-stream",
        headers,
      })
    })
})

/**
 * `media.ticket` in the `server.experimental` group. The header keeps a cross-origin page from minting one with a
 * bare form post, and the origin check keeps it to the server's own pages.
 */
export const makeMediaTicket = Effect.gen(function* () {
  const config = yield* ServerAuth.Config
  const cors = yield* CorsConfig
  return (url: string, request: HttpServerRequest.HttpServerRequest) =>
    Effect.gen(function* () {
      if (
        request.headers[MEDIA_TICKET_HEADER] !== MEDIA_TICKET_HEADER_VALUE ||
        !isAllowedRequestOrigin(request.headers.origin, request.headers.host, cors)
      )
        return yield* new ForbiddenError({ message: "Invalid media ticket request" })
      const target = parseMediaTicketUrl(url, requestRef(request).directory)
      if (!target)
        return yield* new InvalidRequestError({ message: "URL is not an allowed media read route", field: "url" })
      const issued = ServerAuth.issueMediaTicket(target, config, yield* Clock.currentTimeMillis)
      return issued === undefined ? { data: {} } : { data: issued }
    })
})

function matchesIfNoneMatch(ifNoneMatch: string | undefined, etag: string) {
  if (ifNoneMatch === undefined) return false
  return ifNoneMatch.split(",").some((tag) => {
    const trimmed = tag.trim()
    return trimmed === "*" || trimmed.replace(/^w\//i, "") === etag
  })
}
