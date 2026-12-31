import { BlobImage } from "@opencode/core/blob-image"
import { BlobStore } from "@opencode/core/blob-store"
import { Database } from "@opencode/core/database/database"
import { Flag } from "@opencode/core/flag"
import { Location } from "@opencode/core/location"
import { LocationServiceMap } from "@opencode/core/location-service-map"
import { AbsolutePath } from "@opencode/core/schema"
import { SessionBlob } from "@opencode/core/session/blob"
import { FileNotFoundError, MediaVariantUnavailableError, ServiceUnavailableError } from "@opencode/protocol/errors"
import { Global } from "@opencode/util/global"
import { Effect, Stream } from "effect"
import { type HttpServerRequest, HttpServerResponse } from "effect/http"
import { ContentHeaders } from "../content-headers"
import { Immutable } from "../immutable"

const INLINE_IMAGE_MIMES = new Set(["image/png", "image/jpeg", "image/gif", "image/webp"])
const HEADERS = {
  "content-disposition": ContentHeaders.disposition(""),
  "content-security-policy": ContentHeaders.CONTENT_SECURITY_POLICY,
  "referrer-policy": "no-referrer",
  "x-content-type-options": "nosniff",
}

/** `media.*` in the `server.experimental` group; serves only blobs a message or inbox item still references. */
export const makeMedia = Effect.gen(function* () {
  const { db } = yield* Database.Service
  const images = yield* BlobImage.Service
  const global = yield* Global.Service
  const locations = yield* LocationServiceMap.Service
  // The route has no Location of its own, so the flag is read from the server's base configuration, as machines' is.
  const variantsEnabled = Flag.enabled("media_blob").pipe(
    Effect.provide(locations.get(Location.Ref.make({ directory: AbsolutePath.make(global.config) }))),
    Effect.orElseSucceed(() => false),
  )
  const open = Effect.fnUntraced(function* (hash: string, path: string) {
    const blob = yield* SessionBlob.open(db, BlobStore.Hash.make(hash))
    return blob ?? (yield* new FileNotFoundError({ path, message: `Media blob not found: ${hash}` }))
  })

  return {
    get: Effect.fn("MediaHandler.get")(function* (hash: string, request: HttpServerRequest.HttpServerRequest) {
      const blob = yield* open(hash, `/api/experimental/media/${hash}`)
      return yield* Immutable.respond(request, {
        etag: `"${hash}"`,
        bytes: blob.bytes,
        contentType: INLINE_IMAGE_MIMES.has(blob.mime) ? blob.mime : "application/octet-stream",
        headers: HEADERS,
        content: (range) => Effect.succeed(blob.content(range)),
      })
    }),
    variant: Effect.fn("MediaHandler.variant")(function* (
      { hash, variant }: { readonly hash: string; readonly variant: BlobImage.Variant },
      request: HttpServerRequest.HttpServerRequest,
    ) {
      if (!(yield* variantsEnabled))
        return yield* new ServiceUnavailableError({
          message: "Image variants are off. Turn on the media_blob flag.",
          service: "media_blob",
        })
      const blob = yield* open(hash, `/api/experimental/media/${hash}/${variant}`)
      const etag = `"${hash}-${variant}-${BlobImage.Version}"`
      // Answered before the variant is read or made.
      if (BlobImage.supported && Immutable.names(request, etag)) return Immutable.notModified(etag, HEADERS)
      const made = yield* images
        .variant(BlobStore.Hash.make(hash), variant)
        .pipe(Effect.catchTag("BlobImage.BusyError", () => Effect.undefined))
      if (made === undefined) return busy
      if (typeof made === "string")
        return yield* new MediaVariantUnavailableError({
          message: `No ${variant} variant of this media: ${made}`,
          reason: made,
          bytes: blob.bytes,
        })
      return yield* Immutable.respond(request, {
        etag,
        bytes: made.length,
        contentType: "image/webp",
        headers: HEADERS,
        content: ({ offset, length }) => Effect.succeed(Stream.succeed(made.subarray(offset, offset + length))),
      })
    }),
  }
})

/** Unlike the 503 while the flag is off, this one passes, so it says when to ask again. */
const busy = HttpServerResponse.jsonUnsafe(
  {
    _tag: "ServiceUnavailableError",
    message: "Too many image variants are being made",
    service: "media_blob",
  } satisfies typeof ServiceUnavailableError.Encoded,
  { status: 503, headers: { "retry-after": "1" } },
)
