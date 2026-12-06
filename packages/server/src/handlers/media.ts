import { Database } from "@opencode/core/database/database"
import { SessionBlob } from "@opencode/core/session/blob"
import { FileNotFoundError } from "@opencode/protocol/errors"
import { Effect } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { ContentHeaders } from "../content-headers"

const INLINE_IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"])
const CACHE_CONTROL = "private, max-age=31536000, immutable"

/** `media.get` in the `server.experimental` group; serves only blobs a message or inbox item still references. */
export const makeMediaGet = Effect.gen(function* () {
  const database = yield* Database.Service
  const db = database.db
  return (hash: string, request: HttpServerRequest.HttpServerRequest) =>
    Effect.gen(function* () {
      const path = `/api/experimental/media/${hash}`
      const etag = `"${hash}"`
      const headers = {
        "cache-control": CACHE_CONTROL,
        etag,
        "content-disposition": ContentHeaders.disposition(""),
        "content-security-policy": ContentHeaders.CONTENT_SECURITY_POLICY,
        "referrer-policy": "no-referrer",
        "x-content-type-options": "nosniff",
      }
      if (matchesIfNoneMatch(request.headers["if-none-match"], etag)) {
        if (!(yield* SessionBlob.exists(db, hash)))
          return yield* new FileNotFoundError({ path, message: `Media blob not found: ${hash}` })
        return HttpServerResponse.empty({ status: 304, headers })
      }
      const blob = yield* SessionBlob.read(db, hash)
      if (!blob) return yield* new FileNotFoundError({ path, message: `Media blob not found: ${hash}` })
      return HttpServerResponse.uint8Array(blob.data, {
        status: 200,
        contentType: INLINE_IMAGE_MIMES.has(blob.mime) ? blob.mime : "application/octet-stream",
        headers,
      })
    })
})

function matchesIfNoneMatch(ifNoneMatch: string | undefined, etag: string) {
  if (ifNoneMatch === undefined) return false
  return ifNoneMatch.split(",").some((tag) => {
    const trimmed = tag.trim()
    return trimmed === "*" || trimmed.replace(/^w\//i, "") === etag
  })
}
